//! FIPS 204 ML-DSA-65 and ML-DSA-87 portable signing and verification (Stage 2).
//!
//! # Why this lives in `wrfcoin-privacy`
//!
//! Matches `#2169` (`p256_ecdsa.rs`): `wrfcoin-shared-protocol`'s direct
//! runtime dependency budget (`scripts/check-dep-budget.sh`, 30) sits at the
//! ceiling, and `wrfcoin-privacy` is already in its dependency graph with
//! `#![forbid(unsafe_code)]`. Keeping the primitive self-contained here lets
//! consensus code verify hybrid Ed25519 + ML-DSA-65/87 signatures without
//! expanding the consensus crate's direct dependency surface.
//!
//! # Cross-architecture consensus determinism
//!
//! `libcrux-ml-dsa` is pinned to an exact version (`=0.0.12`) with SIMD
//! features disabled, and every function in this module calls the explicit
//! `portable::*` entry points. Every node architecture (`x86_64` Linux/Windows,
//! `aarch64` Linux/macOS, `wasm32`, Android) therefore executes the exact same
//! formally-verified portable Rust algorithm, avoiding platform-specific SIMD
//! edge-case divergence (`RUSTSEC-2026-0125` class).

use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use libcrux_ml_dsa::{ml_dsa_65, ml_dsa_87};
use sha3::{Digest, Sha3_256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Canonical FIPS 204 ML-DSA domain-separation context string bound on every
/// WRFCoin hybrid/PQ signature.
pub const WRFCOIN_MLDSA_CONTEXT: &[u8] = b"wrfcoin.mldsa.v1";

/// Maximum FIPS 204 ML-DSA context string length (255 bytes).
pub const ML_DSA_MAX_CONTEXT_LEN: usize = 255;

/// Deterministic key-generation seed length (32 bytes, FIPS 204 `xi`).
pub const ML_DSA_SEED_LEN: usize = 32;

/// Signing randomness length (32 bytes; all-zero for deterministic mode,
/// OS CSPRNG for hedged production signing).
pub const ML_DSA_SIGNING_RND_LEN: usize = 32;

/// Domain separator for deterministic BIP-39 -> ML-DSA-65 32-byte seed derivation.
pub const ML_DSA_65_SEED_DOMAIN: &[u8] = b"wrfcoin.mldsa65.seed.v1";

/// Domain separator for deterministic BIP-39 -> ML-DSA-87 32-byte seed derivation.
pub const ML_DSA_87_SEED_DOMAIN: &[u8] = b"wrfcoin.mldsa87.seed.v1";

/// ChaCha20-Poly1305 nonce length for sealed PQ seed envelopes (12 bytes).
pub const PQ_SEED_AEAD_NONCE_LEN: usize = 12;

/// ChaCha20-Poly1305 ciphertext length for a sealed 32-byte ML-DSA seed
/// (`32`-byte seed + `16`-byte Poly1305 authentication tag = `48` bytes).
pub const PQ_SEED_AEAD_CIPHERTEXT_LEN: usize = ML_DSA_SEED_LEN + 16;

pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1_952;
pub const ML_DSA_65_SECRET_KEY_LEN: usize = 4_032;
pub const ML_DSA_65_SIGNATURE_LEN: usize = 3_309;

pub const ML_DSA_87_PUBLIC_KEY_LEN: usize = 2_592;
pub const ML_DSA_87_SECRET_KEY_LEN: usize = 4_896;
pub const ML_DSA_87_SIGNATURE_LEN: usize = 4_627;

/// Errors returned by FIPS 204 ML-DSA parsing, signing, and verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MlDsaError {
    InvalidPublicKeyLength { expected: usize, actual: usize },
    InvalidSecretKeyLength { expected: usize, actual: usize },
    InvalidSignatureLength { expected: usize, actual: usize },
    ContextTooLong { actual: usize },
    SigningFailed,
    SignatureInvalid,
    SeedSealFailed,
    SeedUnsealFailed,
}

impl std::fmt::Display for MlDsaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPublicKeyLength { expected, actual } => {
                write!(f, "invalid ML-DSA public key length: expected {expected}, got {actual}")
            },
            Self::InvalidSecretKeyLength { expected, actual } => {
                // secret-copy-ok: formats integer byte lengths only, never secret key material
                write!(f, "invalid ML-DSA secret key length: expected {expected}, got {actual}") // secret-copy-ok: integer byte lengths only
            },
            Self::InvalidSignatureLength { expected, actual } => {
                write!(f, "invalid ML-DSA signature length: expected {expected}, got {actual}")
            },
            Self::ContextTooLong { actual } => {
                write!(
                    f,
                    "ML-DSA context length {actual} exceeds FIPS 204 maximum ({ML_DSA_MAX_CONTEXT_LEN})"
                )
            },
            Self::SigningFailed => write!(f, "ML-DSA signing failed"),
            Self::SignatureInvalid => write!(f, "ML-DSA signature verification failed"),
            Self::SeedSealFailed => write!(f, "PQ seed AEAD sealing failed"), // secret-copy-ok: static error literal only, no secret bytes
            Self::SeedUnsealFailed => write!(f, "PQ seed AEAD unsealing/authentication failed"), // secret-copy-ok: static error literal only, no secret bytes
        }
    }
}

impl std::error::Error for MlDsaError {}

fn derive_seed_with_domain(domain: &[u8], master_seed: &[u8]) -> [u8; ML_DSA_SEED_LEN] {
    let mut h = Sha3_256::new();
    h.update(domain);
    h.update((master_seed.len() as u64).to_le_bytes());
    h.update(master_seed);
    let digest = h.finalize();
    let mut out = [0u8; ML_DSA_SEED_LEN];
    out.copy_from_slice(&digest);
    out
}

/// Deterministically derive a 32-byte ML-DSA-65 `xi` seed from a master wallet
/// seed (for example a 64-byte BIP-39 seed). Shared across CLI, web, and mobile
/// wallets so 12/24-word recovery phrases remain unchanged.
pub fn derive_mldsa65_seed_from_master(master_seed: &[u8]) -> [u8; ML_DSA_SEED_LEN] {
    derive_seed_with_domain(ML_DSA_65_SEED_DOMAIN, master_seed)
}

/// Deterministically derive a 32-byte ML-DSA-87 `xi` seed from a master wallet
/// or governance seed.
pub fn derive_mldsa87_seed_from_master(master_seed: &[u8]) -> [u8; ML_DSA_SEED_LEN] {
    derive_seed_with_domain(ML_DSA_87_SEED_DOMAIN, master_seed)
}

// ============================================================================
// ML-DSA-65 (NIST Level 3 — everyday hybrid PQ suite)
// ============================================================================

/// FIPS 204 ML-DSA-65 verification key (1,952 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa65PublicKey {
    bytes: Box<[u8; ML_DSA_65_PUBLIC_KEY_LEN]>,
}

impl std::fmt::Debug for MlDsa65PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MlDsa65PublicKey({}..)",
            hex::encode(&self.bytes[..8])
        )
    }
}

impl MlDsa65PublicKey {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MlDsaError> {
        let arr: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = raw.try_into().map_err(|_| {
            MlDsaError::InvalidPublicKeyLength {
                expected: ML_DSA_65_PUBLIC_KEY_LEN,
                actual: raw.len(),
            }
        })?;
        Ok(Self {
            bytes: Box::new(arr),
        })
    }

    pub fn as_bytes(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_LEN] {
        &self.bytes
    }

    /// Verify a FIPS 204 ML-DSA-65 signature using the canonical WRFCoin context
    /// ([`WRFCOIN_MLDSA_CONTEXT`]).
    pub fn verify(&self, message: &[u8], signature: &MlDsa65Signature) -> Result<(), MlDsaError> {
        self.verify_with_context(message, WRFCOIN_MLDSA_CONTEXT, signature)
    }

    /// Verify a FIPS 204 ML-DSA-65 signature with an explicit domain context string
    /// (up to 255 bytes; used directly by NIST ACVP vectors and protocol callers).
    pub fn verify_with_context(
        &self,
        message: &[u8],
        context: &[u8],
        signature: &MlDsa65Signature,
    ) -> Result<(), MlDsaError> {
        if context.len() > ML_DSA_MAX_CONTEXT_LEN {
            return Err(MlDsaError::ContextTooLong {
                actual: context.len(),
            });
        }
        let vk = ml_dsa_65::MLDSA65VerificationKey::new(*self.bytes);
        let sig = ml_dsa_65::MLDSA65Signature::new(*signature.bytes);
        ml_dsa_65::portable::verify(&vk, message, context, &sig)
            .map_err(|_| MlDsaError::SignatureInvalid)
    }
}

/// FIPS 204 ML-DSA-65 signing key (4,032 bytes), zeroized on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct MlDsa65SecretKey {
    bytes: Box<[u8; ML_DSA_65_SECRET_KEY_LEN]>,
}

impl std::fmt::Debug for MlDsa65SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MlDsa65SecretKey([REDACTED])")
    }
}

impl MlDsa65SecretKey {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MlDsaError> {
        let arr: [u8; ML_DSA_65_SECRET_KEY_LEN] = raw.try_into().map_err(|_| {
            MlDsaError::InvalidSecretKeyLength {
                expected: ML_DSA_65_SECRET_KEY_LEN,
                actual: raw.len(),
            }
        })?;
        Ok(Self {
            bytes: Box::new(arr),
        })
    }

    pub fn as_bytes(&self) -> &[u8; ML_DSA_65_SECRET_KEY_LEN] {
        &self.bytes
    }

    /// Sign `message` under the canonical WRFCoin context ([`WRFCOIN_MLDSA_CONTEXT`])
    /// using hedged OS randomness.
    pub fn sign(&self, message: &[u8]) -> Result<MlDsa65Signature, MlDsaError> {
        let mut rnd = [0u8; ML_DSA_SIGNING_RND_LEN];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut rnd);
        let res = self.sign_with_context_and_rnd(message, WRFCOIN_MLDSA_CONTEXT, rnd);
        rnd.zeroize();
        res
    }

    /// Sign `message` with an explicit context and 32-byte randomness (`[0u8; 32]`
    /// for FIPS 204 deterministic signing).
    pub fn sign_with_context_and_rnd(
        &self,
        message: &[u8],
        context: &[u8],
        rnd: [u8; ML_DSA_SIGNING_RND_LEN],
    ) -> Result<MlDsa65Signature, MlDsaError> {
        if context.len() > ML_DSA_MAX_CONTEXT_LEN {
            return Err(MlDsaError::ContextTooLong {
                actual: context.len(),
            });
        }
        let mut sk_raw = *self.bytes;
        let sk = ml_dsa_65::MLDSA65SigningKey::new(sk_raw);
        sk_raw.zeroize();
        let sig = ml_dsa_65::portable::sign(&sk, message, context, rnd)
            .map_err(|_| MlDsaError::SigningFailed)?;
        MlDsa65Signature::from_bytes(sig.as_ref())
    }
}

/// FIPS 204 ML-DSA-65 signature (3,309 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa65Signature {
    bytes: Box<[u8; ML_DSA_65_SIGNATURE_LEN]>,
}

impl std::fmt::Debug for MlDsa65Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MlDsa65Signature({}..)",
            hex::encode(&self.bytes[..8])
        )
    }
}

impl MlDsa65Signature {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MlDsaError> {
        let arr: [u8; ML_DSA_65_SIGNATURE_LEN] = raw.try_into().map_err(|_| {
            MlDsaError::InvalidSignatureLength {
                expected: ML_DSA_65_SIGNATURE_LEN,
                actual: raw.len(),
            }
        })?;
        Ok(Self {
            bytes: Box::new(arr),
        })
    }

    pub fn as_bytes(&self) -> &[u8; ML_DSA_65_SIGNATURE_LEN] {
        &self.bytes
    }
}

/// FIPS 204 ML-DSA-65 keypair (public key + zeroizing secret key).
pub struct MlDsa65KeyPair {
    pub public_key: MlDsa65PublicKey,
    pub secret_key: MlDsa65SecretKey,
}

impl std::fmt::Debug for MlDsa65KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MlDsa65KeyPair")
            .field("public_key", &self.public_key)
            .field("secret_key", &self.secret_key)
            .finish()
    }
}

impl MlDsa65KeyPair {
    /// Generate an ML-DSA-65 keypair deterministically from a 32-byte `xi` seed.
    pub fn from_seed(seed: [u8; ML_DSA_SEED_LEN]) -> Self {
        let kp = ml_dsa_65::portable::generate_key_pair(seed);
        let public_key = MlDsa65PublicKey::from_bytes(kp.verification_key.as_ref())
            .expect("libcrux ML-DSA-65 verification key is always 1952 bytes");
        let secret_key = MlDsa65SecretKey::from_bytes(kp.signing_key.as_ref())
            .expect("libcrux ML-DSA-65 signing key is always 4032 bytes");
        Self {
            public_key,
            secret_key,
        }
    }

    /// Generate a fresh random ML-DSA-65 keypair from OS entropy.
    pub fn generate() -> Self {
        let mut seed = [0u8; ML_DSA_SEED_LEN];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
        let kp = Self::from_seed(seed);
        seed.zeroize();
        kp
    }
}

// ============================================================================
// ML-DSA-87 (NIST Level 5 — conservative governance & root hybrid PQ suite)
// ============================================================================

/// FIPS 204 ML-DSA-87 verification key (2,592 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa87PublicKey {
    bytes: Box<[u8; ML_DSA_87_PUBLIC_KEY_LEN]>,
}

impl std::fmt::Debug for MlDsa87PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MlDsa87PublicKey({}..)",
            hex::encode(&self.bytes[..8])
        )
    }
}

impl MlDsa87PublicKey {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MlDsaError> {
        let arr: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = raw.try_into().map_err(|_| {
            MlDsaError::InvalidPublicKeyLength {
                expected: ML_DSA_87_PUBLIC_KEY_LEN,
                actual: raw.len(),
            }
        })?;
        Ok(Self {
            bytes: Box::new(arr),
        })
    }

    pub fn as_bytes(&self) -> &[u8; ML_DSA_87_PUBLIC_KEY_LEN] {
        &self.bytes
    }

    /// Verify a FIPS 204 ML-DSA-87 signature using the canonical WRFCoin context
    /// ([`WRFCOIN_MLDSA_CONTEXT`]).
    pub fn verify(&self, message: &[u8], signature: &MlDsa87Signature) -> Result<(), MlDsaError> {
        self.verify_with_context(message, WRFCOIN_MLDSA_CONTEXT, signature)
    }

    /// Verify a FIPS 204 ML-DSA-87 signature with an explicit domain context string.
    pub fn verify_with_context(
        &self,
        message: &[u8],
        context: &[u8],
        signature: &MlDsa87Signature,
    ) -> Result<(), MlDsaError> {
        if context.len() > ML_DSA_MAX_CONTEXT_LEN {
            return Err(MlDsaError::ContextTooLong {
                actual: context.len(),
            });
        }
        let vk = ml_dsa_87::MLDSA87VerificationKey::new(*self.bytes);
        let sig = ml_dsa_87::MLDSA87Signature::new(*signature.bytes);
        ml_dsa_87::portable::verify(&vk, message, context, &sig)
            .map_err(|_| MlDsaError::SignatureInvalid)
    }
}

/// FIPS 204 ML-DSA-87 signing key (4,896 bytes), zeroized on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct MlDsa87SecretKey {
    bytes: Box<[u8; ML_DSA_87_SECRET_KEY_LEN]>,
}

impl std::fmt::Debug for MlDsa87SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MlDsa87SecretKey([REDACTED])")
    }
}

impl MlDsa87SecretKey {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MlDsaError> {
        let arr: [u8; ML_DSA_87_SECRET_KEY_LEN] = raw.try_into().map_err(|_| {
            MlDsaError::InvalidSecretKeyLength {
                expected: ML_DSA_87_SECRET_KEY_LEN,
                actual: raw.len(),
            }
        })?;
        Ok(Self {
            bytes: Box::new(arr),
        })
    }

    pub fn as_bytes(&self) -> &[u8; ML_DSA_87_SECRET_KEY_LEN] {
        &self.bytes
    }

    /// Sign `message` under the canonical WRFCoin context ([`WRFCOIN_MLDSA_CONTEXT`])
    /// using hedged OS randomness.
    pub fn sign(&self, message: &[u8]) -> Result<MlDsa87Signature, MlDsaError> {
        let mut rnd = [0u8; ML_DSA_SIGNING_RND_LEN];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut rnd);
        let res = self.sign_with_context_and_rnd(message, WRFCOIN_MLDSA_CONTEXT, rnd);
        rnd.zeroize();
        res
    }

    /// Sign `message` with an explicit context and 32-byte randomness (`[0u8; 32]`
    /// for FIPS 204 deterministic signing).
    pub fn sign_with_context_and_rnd(
        &self,
        message: &[u8],
        context: &[u8],
        rnd: [u8; ML_DSA_SIGNING_RND_LEN],
    ) -> Result<MlDsa87Signature, MlDsaError> {
        if context.len() > ML_DSA_MAX_CONTEXT_LEN {
            return Err(MlDsaError::ContextTooLong {
                actual: context.len(),
            });
        }
        let mut sk_raw = *self.bytes;
        let sk = ml_dsa_87::MLDSA87SigningKey::new(sk_raw);
        sk_raw.zeroize();
        let sig = ml_dsa_87::portable::sign(&sk, message, context, rnd)
            .map_err(|_| MlDsaError::SigningFailed)?;
        MlDsa87Signature::from_bytes(sig.as_ref())
    }
}

/// FIPS 204 ML-DSA-87 signature (4,627 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa87Signature {
    bytes: Box<[u8; ML_DSA_87_SIGNATURE_LEN]>,
}

impl std::fmt::Debug for MlDsa87Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MlDsa87Signature({}..)",
            hex::encode(&self.bytes[..8])
        )
    }
}

impl MlDsa87Signature {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MlDsaError> {
        let arr: [u8; ML_DSA_87_SIGNATURE_LEN] = raw.try_into().map_err(|_| {
            MlDsaError::InvalidSignatureLength {
                expected: ML_DSA_87_SIGNATURE_LEN,
                actual: raw.len(),
            }
        })?;
        Ok(Self {
            bytes: Box::new(arr),
        })
    }

    pub fn as_bytes(&self) -> &[u8; ML_DSA_87_SIGNATURE_LEN] {
        &self.bytes
    }
}

/// FIPS 204 ML-DSA-87 keypair (public key + zeroizing secret key).
pub struct MlDsa87KeyPair {
    pub public_key: MlDsa87PublicKey,
    pub secret_key: MlDsa87SecretKey,
}

impl std::fmt::Debug for MlDsa87KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MlDsa87KeyPair")
            .field("public_key", &self.public_key)
            .field("secret_key", &self.secret_key)
            .finish()
    }
}

impl MlDsa87KeyPair {
    /// Generate an ML-DSA-87 keypair deterministically from a 32-byte `xi` seed.
    pub fn from_seed(seed: [u8; ML_DSA_SEED_LEN]) -> Self {
        let kp = ml_dsa_87::portable::generate_key_pair(seed);
        let public_key = MlDsa87PublicKey::from_bytes(kp.verification_key.as_ref())
            .expect("libcrux ML-DSA-87 verification key is always 2592 bytes");
        let secret_key = MlDsa87SecretKey::from_bytes(kp.signing_key.as_ref())
            .expect("libcrux ML-DSA-87 signing key is always 4896 bytes");
        Self {
            public_key,
            secret_key,
        }
    }

    /// Generate a fresh random ML-DSA-87 keypair from OS entropy.
    pub fn generate() -> Self {
        let mut seed = [0u8; ML_DSA_SEED_LEN];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
        let kp = Self::from_seed(seed);
        seed.zeroize();
        kp
    }
}

/// Encrypt a 32-byte ML-DSA seed under a hardware-derived 32-byte `kek` using
/// ChaCha20-Poly1305 with associated data `aad`.
pub fn seal_pq_seed_aead(
    kek: &[u8; 32],
    nonce: &[u8; PQ_SEED_AEAD_NONCE_LEN],
    aad: &[u8],
    seed: &[u8; ML_DSA_SEED_LEN],
) -> Result<[u8; PQ_SEED_AEAD_CIPHERTEXT_LEN], MlDsaError> {
    let cipher = ChaCha20Poly1305::new(kek.into());
    let ct = cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: seed.as_slice(),
                aad,
            },
        )
        .map_err(|_| MlDsaError::SeedSealFailed)?;
    let out: [u8; PQ_SEED_AEAD_CIPHERTEXT_LEN] =
        ct.try_into().map_err(|_| MlDsaError::SeedSealFailed)?;
    Ok(out)
}

/// Decrypt and authenticate a sealed 32-byte ML-DSA seed under `kek`, returning
/// a [`Zeroizing`] buffer that wipes the plaintext seed on drop.
pub fn unseal_pq_seed_aead(
    kek: &[u8; 32],
    nonce: &[u8; PQ_SEED_AEAD_NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8; PQ_SEED_AEAD_CIPHERTEXT_LEN],
) -> Result<Zeroizing<[u8; ML_DSA_SEED_LEN]>, MlDsaError> {
    let cipher = ChaCha20Poly1305::new(kek.into());
    let mut pt = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext.as_slice(),
                aad,
            },
        )
        .map_err(|_| MlDsaError::SeedUnsealFailed)?;
    if pt.len() != ML_DSA_SEED_LEN {
        pt.zeroize();
        return Err(MlDsaError::SeedUnsealFailed);
    }
    let mut out = Zeroizing::new([0u8; ML_DSA_SEED_LEN]);
    out.copy_from_slice(&pt);
    pt.zeroize();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mldsa65_roundtrip_tamper_and_context_separation() {
        let kp = MlDsa65KeyPair::from_seed([0x11; 32]);
        let msg = b"wrfcoin.sig.v3 mldsa65 test payload";
        let sig = kp
            .secret_key
            .sign_with_context_and_rnd(msg, WRFCOIN_MLDSA_CONTEXT, [0x22; 32])
            .expect("sign");

        assert_eq!(kp.public_key.verify(msg, &sig), Ok(()));
        // Wrong message fails.
        assert_eq!(
            kp.public_key.verify(b"tampered", &sig),
            Err(MlDsaError::SignatureInvalid)
        );
        // Wrong context fails (including empty context).
        assert_eq!(
            kp.public_key.verify_with_context(msg, b"", &sig),
            Err(MlDsaError::SignatureInvalid)
        );
        assert_eq!(
            kp.public_key
                .verify_with_context(msg, b"wrfcoin.mldsa.v2", &sig),
            Err(MlDsaError::SignatureInvalid)
        );
        // Single bit flip in signature fails.
        let mut bad_sig_bytes = *sig.as_bytes();
        bad_sig_bytes[17] ^= 0x01;
        let bad_sig = MlDsa65Signature::from_bytes(&bad_sig_bytes).unwrap();
        assert_eq!(
            kp.public_key.verify(msg, &bad_sig),
            Err(MlDsaError::SignatureInvalid)
        );
        // Wrong key fails.
        let other = MlDsa65KeyPair::from_seed([0x33; 32]);
        assert_eq!(
            other.public_key.verify(msg, &sig),
            Err(MlDsaError::SignatureInvalid)
        );
        // Overlong context fails cleanly.
        assert_eq!(
            kp.public_key.verify_with_context(msg, &[0u8; 256], &sig),
            Err(MlDsaError::ContextTooLong { actual: 256 })
        );
    }

    #[test]
    fn mldsa87_roundtrip_tamper_and_context_separation() {
        let kp = MlDsa87KeyPair::from_seed([0x44; 32]);
        let msg = b"wrfcoin.sig.v3 governance root test payload";
        let sig = kp
            .secret_key
            .sign_with_context_and_rnd(msg, WRFCOIN_MLDSA_CONTEXT, [0x55; 32])
            .expect("sign");

        assert_eq!(kp.public_key.verify(msg, &sig), Ok(()));
        assert_eq!(
            kp.public_key.verify_with_context(msg, b"", &sig),
            Err(MlDsaError::SignatureInvalid)
        );
        let mut bad_sig_bytes = *sig.as_bytes();
        bad_sig_bytes[0] ^= 0x80;
        let bad_sig = MlDsa87Signature::from_bytes(&bad_sig_bytes).unwrap();
        assert_eq!(
            kp.public_key.verify(msg, &bad_sig),
            Err(MlDsaError::SignatureInvalid)
        );
    }

    #[test]
    fn deterministic_seed_derivation_separates_parameter_sets() {
        let master = [0xABu8; 64];
        let s65_a = derive_mldsa65_seed_from_master(&master);
        let s65_b = derive_mldsa65_seed_from_master(&master);
        let s87 = derive_mldsa87_seed_from_master(&master);
        assert_eq!(s65_a, s65_b);
        assert_ne!(s65_a, s87);
    }

    #[test]
    fn debug_redacts_secret_keys() {
        let kp65 = MlDsa65KeyPair::from_seed([0x77; 32]);
        let kp87 = MlDsa87KeyPair::from_seed([0x88; 32]);
        let dbg65 = format!("{:?}", kp65.secret_key); // secret-leak-ok: tests manual Debug redaction impl
        let dbg87 = format!("{:?}", kp87.secret_key); // secret-leak-ok: tests manual Debug redaction impl
        assert!(dbg65.contains("REDACTED"));
        assert!(dbg87.contains("REDACTED"));
    }
}
