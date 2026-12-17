//! Algorithm-tagged keys, signatures, key identifiers, and v2 address derivation
//! for cryptographic agility and post-quantum signature transitions.
//!
//! Pure foundation types (Stage 1A): zero new crate dependencies, zero changes
//! to existing `Block`, `Transaction`, or checkpoint `bincode` layouts.
//! Downstream consensus subsystems (including BFT finality votes/validator sets
//! and account authorization upgrades) import these canonical tagged containers
//! directly so every new signed surface is algorithm-agile from day one.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha3::{Digest, Sha3_256};
use thiserror::Error;

use crate::common::types::Address;
use crate::crypto::chain_binding::pq_hybrid_sig_v1_active;
use crate::crypto::signature::{PublicKey, Signature};

pub use wrfcoin_privacy::ml_dsa::{
    ML_DSA_65_SEED_DOMAIN, ML_DSA_87_SEED_DOMAIN, MlDsa65KeyPair, MlDsa65PublicKey,
    MlDsa65SecretKey, MlDsa65Signature, MlDsa87KeyPair, MlDsa87PublicKey, MlDsa87SecretKey,
    MlDsa87Signature, MlDsaError, WRFCOIN_MLDSA_CONTEXT, derive_mldsa65_seed_from_master,
    derive_mldsa87_seed_from_master,
};

/// Domain separator for canonical 32-byte `KeyId` derivation.
pub const KEY_ID_DOMAIN: &[u8] = b"wrfcoin.key_id.v1";

/// Domain separator for algorithm-tagged 20-byte `Address` derivation (`addr_v2`).
pub const ADDRESS_V2_DOMAIN: &[u8] = b"wrfcoin.addr.v2";

/// Domain separator for suite-bound v3 signing preimages (commits `CryptoSuiteId`
/// inside the signed bytes to prevent hybrid-to-classical stripping/downgrade).
pub const TAGGED_SIG_PREIMAGE_V3_DOMAIN: &[u8] = b"wrfcoin.sig.v3";

/// Exact byte lengths of standardized classical and FIPS 204 / FIPS 205 primitives.
pub const ED25519_PUBKEY_LEN: usize = 32;
pub const ED25519_SIG_LEN: usize = 64;
pub const P256_SEC1_UNCOMPRESSED_PUBKEY_LEN: usize = 65;
pub const P256_SIG_MIN_LEN: usize = 64;
pub const P256_SIG_MAX_LEN: usize = 72;
pub const ML_DSA_65_PUBKEY_LEN: usize = 1_952;
pub const ML_DSA_65_SIG_LEN: usize = 3_309;
pub const ML_DSA_87_PUBKEY_LEN: usize = 2_592;
pub const ML_DSA_87_SIG_LEN: usize = 4_627;
pub const SLH_DSA_SHA2_192S_PUBKEY_LEN: usize = 48;
pub const SLH_DSA_SHA2_192S_SIG_LEN: usize = 16_224;

/// Errors returned when parsing, encoding, or verifying algorithm-tagged crypto objects.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AgilityError {
    #[error("empty tagged payload")]
    EmptyPayload,
    #[error("unknown or reserved crypto suite tag: 0x{0:02x}")]
    UnknownSuite(u8),
    #[error("invalid public key length for suite {suite:?}: expected {expected}, got {actual}")]
    InvalidPublicKeyLength {
        suite: CryptoSuiteId,
        expected: &'static str,
        actual: usize,
    },
    #[error("invalid signature length for suite {suite:?}: expected {expected}, got {actual}")]
    InvalidSignatureLength {
        suite: CryptoSuiteId,
        expected: &'static str,
        actual: usize,
    },
    #[error("malformed Ed25519 key or signature component")]
    MalformedEd25519,
    #[error("invalid hex encoding")]
    InvalidHex,
    #[error("suite mismatch: public key is {pubkey:?}, signature is {signature:?}")]
    SuiteMismatch {
        pubkey: CryptoSuiteId,
        signature: CryptoSuiteId,
    },
    #[error("crypto suite {0:?} is forbidden in consensus verification")]
    SuiteForbiddenInConsensus(CryptoSuiteId),
    #[error("crypto suite {0:?} verifier is not active in this stage")]
    SuiteNotActiveYet(CryptoSuiteId),
    #[error("signature verification failed for suite {0:?}")]
    VerificationFailed(CryptoSuiteId),
}

/// Canonical 1-byte algorithm tag shared across keys, signatures, key-registry
/// epochs, BFT finality votes, and v2 address derivation.
///
/// Tag `0x00` is permanently reserved/invalid (fail-closed zero-init guard).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum CryptoSuiteId {
    /// Classical Ed25519 (strict verification).
    Ed25519 = 0x01,
    /// NIST P-256 ECDSA (WebAuthn passkeys & security keys, low-s).
    P256WebAuthn = 0x02,
    /// Off-chain wallet login only (secp256k1 / EIP-191); rejected by consensus.
    Secp256k1OffChain = 0x03,
    /// Hybrid Ed25519 + ML-DSA-65 (FIPS 204): everyday PQ transition suite.
    HybridEd25519MlDsa65 = 0x10,
    /// Hybrid Ed25519 + ML-DSA-87 (FIPS 204): conservative choice for governance & roots.
    HybridEd25519MlDsa87 = 0x11,
    /// Pure ML-DSA-65 (FIPS 204): future post-hybrid operational suite.
    MlDsa65 = 0x12,
    /// Pure ML-DSA-87 (FIPS 204): future post-hybrid conservative suite.
    MlDsa87 = 0x13,
    /// Hybrid Ed25519 + SLH-DSA-SHA2-192s (FIPS 205): optional hash-based root backup.
    HybridEd25519SlhDsa192s = 0x14,
    /// Hybrid WebAuthn P-256 + ML-DSA-65: future PQ passkey / co-signed WebAuthn suite.
    HybridP256WebAuthnMlDsa65 = 0x20,
}

impl CryptoSuiteId {
    /// Decode a 1-byte wire tag. Returns `Err(UnknownSuite)` for `0x00` and any unassigned byte.
    pub const fn from_tag(tag: u8) -> Result<Self, AgilityError> {
        match tag {
            0x01 => Ok(Self::Ed25519),
            0x02 => Ok(Self::P256WebAuthn),
            0x03 => Ok(Self::Secp256k1OffChain),
            0x10 => Ok(Self::HybridEd25519MlDsa65),
            0x11 => Ok(Self::HybridEd25519MlDsa87),
            0x12 => Ok(Self::MlDsa65),
            0x13 => Ok(Self::MlDsa87),
            0x14 => Ok(Self::HybridEd25519SlhDsa192s),
            0x20 => Ok(Self::HybridP256WebAuthnMlDsa65),
            other => Err(AgilityError::UnknownSuite(other)),
        }
    }

    /// Canonical 1-byte wire tag.
    pub const fn tag(self) -> u8 {
        self as u8
    }

    /// Canonical lowercase snake_case identifier for JSON/API representations.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::P256WebAuthn => "p256_webauthn",
            Self::Secp256k1OffChain => "secp256k1_offchain",
            Self::HybridEd25519MlDsa65 => "hybrid_ed25519_mldsa65",
            Self::HybridEd25519MlDsa87 => "hybrid_ed25519_mldsa87",
            Self::MlDsa65 => "mldsa65",
            Self::MlDsa87 => "mldsa87",
            Self::HybridEd25519SlhDsa192s => "hybrid_ed25519_slhdsa192s",
            Self::HybridP256WebAuthnMlDsa65 => "hybrid_p256_webauthn_mldsa65",
        }
    }

    /// True if this suite is permitted on consensus-verified paths (once its feature is active).
    pub const fn is_consensus_allowed(self) -> bool {
        !matches!(self, Self::Secp256k1OffChain)
    }

    /// True if this suite includes a post-quantum signature component.
    pub const fn is_post_quantum(self) -> bool {
        matches!(
            self,
            Self::HybridEd25519MlDsa65
                | Self::HybridEd25519MlDsa87
                | Self::MlDsa65
                | Self::MlDsa87
                | Self::HybridEd25519SlhDsa192s
                | Self::HybridP256WebAuthnMlDsa65
        )
    }

    /// True if this suite requires verifying both a classical and a post-quantum component.
    pub const fn is_hybrid(self) -> bool {
        matches!(
            self,
            Self::HybridEd25519MlDsa65
                | Self::HybridEd25519MlDsa87
                | Self::HybridEd25519SlhDsa192s
                | Self::HybridP256WebAuthnMlDsa65
        )
    }

    /// Hard consensus invariant: upgrading an existing classical address to any
    /// post-quantum or hybrid suite MUST immediately switch off standalone
    /// classical-only signing (`Ed25519` / `P256WebAuthn`) for that address.
    pub const fn disables_classical_only_on_upgrade(self) -> bool {
        self.is_post_quantum()
    }

    /// Validate public-key byte length for this suite.
    pub fn validate_pubkey_len(self, len: usize) -> Result<(), AgilityError> {
        let ok = match self {
            Self::Ed25519 => len == ED25519_PUBKEY_LEN,
            Self::P256WebAuthn => len == P256_SEC1_UNCOMPRESSED_PUBKEY_LEN,
            Self::Secp256k1OffChain => len == 33 || len == 65,
            Self::HybridEd25519MlDsa65 => len == ED25519_PUBKEY_LEN + ML_DSA_65_PUBKEY_LEN,
            Self::HybridEd25519MlDsa87 => len == ED25519_PUBKEY_LEN + ML_DSA_87_PUBKEY_LEN,
            Self::MlDsa65 => len == ML_DSA_65_PUBKEY_LEN,
            Self::MlDsa87 => len == ML_DSA_87_PUBKEY_LEN,
            Self::HybridEd25519SlhDsa192s => {
                len == ED25519_PUBKEY_LEN + SLH_DSA_SHA2_192S_PUBKEY_LEN
            },
            Self::HybridP256WebAuthnMlDsa65 => {
                len == P256_SEC1_UNCOMPRESSED_PUBKEY_LEN + ML_DSA_65_PUBKEY_LEN
            },
        };
        if ok {
            Ok(())
        } else {
            Err(AgilityError::InvalidPublicKeyLength {
                suite: self,
                expected: self.expected_pubkey_len_desc(),
                actual: len,
            })
        }
    }

    /// Validate signature byte length for this suite.
    pub fn validate_signature_len(self, len: usize) -> Result<(), AgilityError> {
        let ok = match self {
            Self::Ed25519 => len == ED25519_SIG_LEN,
            Self::P256WebAuthn => (P256_SIG_MIN_LEN..=P256_SIG_MAX_LEN).contains(&len),
            Self::Secp256k1OffChain => len == 64 || len == 65,
            Self::HybridEd25519MlDsa65 => len == ED25519_SIG_LEN + ML_DSA_65_SIG_LEN,
            Self::HybridEd25519MlDsa87 => len == ED25519_SIG_LEN + ML_DSA_87_SIG_LEN,
            Self::MlDsa65 => len == ML_DSA_65_SIG_LEN,
            Self::MlDsa87 => len == ML_DSA_87_SIG_LEN,
            Self::HybridEd25519SlhDsa192s => len == ED25519_SIG_LEN + SLH_DSA_SHA2_192S_SIG_LEN,
            Self::HybridP256WebAuthnMlDsa65 => {
                let min = P256_SIG_MIN_LEN + ML_DSA_65_SIG_LEN;
                let max = P256_SIG_MAX_LEN + ML_DSA_65_SIG_LEN;
                (min..=max).contains(&len)
            },
        };
        if ok {
            Ok(())
        } else {
            Err(AgilityError::InvalidSignatureLength {
                suite: self,
                expected: self.expected_sig_len_desc(),
                actual: len,
            })
        }
    }

    const fn expected_pubkey_len_desc(self) -> &'static str {
        match self {
            Self::Ed25519 => "32",
            Self::P256WebAuthn => "65",
            Self::Secp256k1OffChain => "33 or 65",
            Self::HybridEd25519MlDsa65 => "1984 (32 + 1952)",
            Self::HybridEd25519MlDsa87 => "2624 (32 + 2592)",
            Self::MlDsa65 => "1952",
            Self::MlDsa87 => "2592",
            Self::HybridEd25519SlhDsa192s => "80 (32 + 48)",
            Self::HybridP256WebAuthnMlDsa65 => "2017 (65 + 1952)",
        }
    }

    const fn expected_sig_len_desc(self) -> &'static str {
        match self {
            Self::Ed25519 => "64",
            Self::P256WebAuthn => "64..=72",
            Self::Secp256k1OffChain => "64 or 65",
            Self::HybridEd25519MlDsa65 => "3373 (64 + 3309)",
            Self::HybridEd25519MlDsa87 => "4691 (64 + 4627)",
            Self::MlDsa65 => "3309",
            Self::MlDsa87 => "4627",
            Self::HybridEd25519SlhDsa192s => "16288 (64 + 16224)",
            Self::HybridP256WebAuthnMlDsa65 => "3373..=3381",
        }
    }
}

impl Serialize for CryptoSuiteId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u8(self.tag())
    }
}

impl<'de> Deserialize<'de> for CryptoSuiteId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let tag = u8::deserialize(deserializer)?;
        Self::from_tag(tag).map_err(serde::de::Error::custom)
    }
}

/// Fixed 32-byte key identifier (`SHA3-256("wrfcoin.key_id.v1" || alg_tag || key_bytes)`).
///
/// Used on high-frequency paths (receipts, BFT votes, block headers, attestations)
/// to reference registered keys without repeating multi-kilobyte PQ public keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeyId(pub [u8; 32]);

impl KeyId {
    /// Derive the canonical 32-byte `KeyId` from an algorithm tag and raw key bytes.
    pub fn from_tagged_parts(suite: CryptoSuiteId, key_bytes: &[u8]) -> Self {
        let mut h = Sha3_256::new();
        h.update(KEY_ID_DOMAIN);
        h.update([suite.tag()]);
        h.update(key_bytes);
        let digest = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        Self(out)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

/// Algorithm-tagged public key (`alg_tag || key_bytes`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaggedPublicKey {
    suite: CryptoSuiteId,
    bytes: Vec<u8>,
}

impl Serialize for TaggedPublicKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.to_hex())
        } else {
            serializer.serialize_bytes(&self.to_tagged_bytes())
        }
    }
}

impl<'de> Deserialize<'de> for TaggedPublicKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            Self::from_hex(&s).map_err(serde::de::Error::custom)
        } else {
            struct TaggedBytesVisitor;
            impl<'de> serde::de::Visitor<'de> for TaggedBytesVisitor {
                type Value = TaggedPublicKey;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("canonical tagged public key bytes (alg_tag || key_bytes)")
                }

                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                    TaggedPublicKey::from_tagged_bytes(v).map_err(E::custom)
                }

                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut buf = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                    while let Some(b) = seq.next_element::<u8>()? {
                        buf.push(b);
                    }
                    TaggedPublicKey::from_tagged_bytes(&buf).map_err(serde::de::Error::custom)
                }
            }
            deserializer.deserialize_bytes(TaggedBytesVisitor)
        }
    }
}

impl TaggedPublicKey {
    /// Construct and strictly validate a tagged public key.
    pub fn new(suite: CryptoSuiteId, bytes: Vec<u8>) -> Result<Self, AgilityError> {
        suite.validate_pubkey_len(bytes.len())?;
        // Validate the Ed25519 prefix structurally for Ed25519 and Ed25519-hybrid suites.
        if matches!(
            suite,
            CryptoSuiteId::Ed25519
                | CryptoSuiteId::HybridEd25519MlDsa65
                | CryptoSuiteId::HybridEd25519MlDsa87
                | CryptoSuiteId::HybridEd25519SlhDsa192s
        ) {
            PublicKey::from_bytes(&bytes[..ED25519_PUBKEY_LEN])
                .map_err(|_| AgilityError::MalformedEd25519)?;
        }
        Ok(Self { suite, bytes })
    }

    /// Wrap an existing Ed25519 `PublicKey` as a tagged `0x01` key.
    pub fn from_ed25519(pk: &PublicKey) -> Self {
        Self {
            suite: CryptoSuiteId::Ed25519,
            bytes: pk.as_bytes().to_vec(),
        }
    }

    /// Combine an Ed25519 public key and an ML-DSA-65 verification key into a
    /// canonical `0x10` (`HybridEd25519MlDsa65`) tagged public key.
    pub fn from_hybrid_ed25519_mldsa65(ed: &PublicKey, pq: &MlDsa65PublicKey) -> Self {
        let mut bytes = Vec::with_capacity(ED25519_PUBKEY_LEN + ML_DSA_65_PUBKEY_LEN);
        bytes.extend_from_slice(ed.as_bytes());
        bytes.extend_from_slice(pq.as_bytes());
        Self {
            suite: CryptoSuiteId::HybridEd25519MlDsa65,
            bytes,
        }
    }

    /// Combine an Ed25519 public key and an ML-DSA-87 verification key into a
    /// canonical `0x11` (`HybridEd25519MlDsa87`) tagged public key.
    pub fn from_hybrid_ed25519_mldsa87(ed: &PublicKey, pq: &MlDsa87PublicKey) -> Self {
        let mut bytes = Vec::with_capacity(ED25519_PUBKEY_LEN + ML_DSA_87_PUBKEY_LEN);
        bytes.extend_from_slice(ed.as_bytes());
        bytes.extend_from_slice(pq.as_bytes());
        Self {
            suite: CryptoSuiteId::HybridEd25519MlDsa87,
            bytes,
        }
    }

    /// Decode from canonical wire bytes (`alg_tag || exact_key_bytes`, no trailing bytes).
    pub fn from_tagged_bytes(raw: &[u8]) -> Result<Self, AgilityError> {
        let (&tag, rest) = raw.split_first().ok_or(AgilityError::EmptyPayload)?;
        let suite = CryptoSuiteId::from_tag(tag)?;
        Self::new(suite, rest.to_vec())
    }

    /// Encode to canonical wire bytes (`alg_tag || key_bytes`).
    pub fn to_tagged_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + self.bytes.len());
        out.push(self.suite.tag());
        out.extend_from_slice(&self.bytes);
        out
    }

    pub fn from_hex(s: &str) -> Result<Self, AgilityError> {
        let raw =
            hex::decode(s.strip_prefix("0x").unwrap_or(s)).map_err(|_| AgilityError::InvalidHex)?;
        Self::from_tagged_bytes(&raw)
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.to_tagged_bytes())
    }

    pub const fn suite(&self) -> CryptoSuiteId {
        self.suite
    }

    pub fn key_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Canonical 32-byte `KeyId`.
    pub fn key_id(&self) -> KeyId {
        KeyId::from_tagged_parts(self.suite, &self.bytes)
    }

    /// Domain-separated 20-byte `Address` (`addr_v2`), distinct from legacy untagged Ed25519
    /// and passkey v1 address derivations.
    pub fn derive_address_v2(&self) -> Address {
        let mut h = Sha3_256::new();
        h.update(ADDRESS_V2_DOMAIN);
        h.update([self.suite.tag()]);
        h.update(&self.bytes);
        let digest = h.finalize();
        let mut addr = [0u8; 20];
        addr.copy_from_slice(&digest[..20]);
        Address::new(addr)
    }

    /// Extract the classical Ed25519 public key for `Ed25519` or Ed25519-hybrid suites.
    pub fn ed25519_component(&self) -> Option<PublicKey> {
        match self.suite {
            CryptoSuiteId::Ed25519
            | CryptoSuiteId::HybridEd25519MlDsa65
            | CryptoSuiteId::HybridEd25519MlDsa87
            | CryptoSuiteId::HybridEd25519SlhDsa192s => {
                let slice = self.bytes.get(..ED25519_PUBKEY_LEN)?;
                PublicKey::from_bytes(slice).ok()
            },
            _ => None,
        }
    }

    /// Extract the ML-DSA-65 public key component for `HybridEd25519MlDsa65` or `MlDsa65`.
    pub fn mldsa65_component(&self) -> Option<MlDsa65PublicKey> {
        let slice = match self.suite {
            CryptoSuiteId::HybridEd25519MlDsa65 => self.bytes.get(ED25519_PUBKEY_LEN..)?,
            CryptoSuiteId::MlDsa65 => self.bytes.as_slice(),
            _ => return None,
        };
        MlDsa65PublicKey::from_bytes(slice).ok()
    }

    /// Extract the ML-DSA-87 public key component for `HybridEd25519MlDsa87` or `MlDsa87`.
    pub fn mldsa87_component(&self) -> Option<MlDsa87PublicKey> {
        let slice = match self.suite {
            CryptoSuiteId::HybridEd25519MlDsa87 => self.bytes.get(ED25519_PUBKEY_LEN..)?,
            CryptoSuiteId::MlDsa87 => self.bytes.as_slice(),
            _ => return None,
        };
        MlDsa87PublicKey::from_bytes(slice).ok()
    }

    /// Verify a tagged signature over `message` under the Stage 1 classical-only
    /// policy (`pq_hybrid_active = false`).
    ///
    /// Preserves pre-activation behavior: `Ed25519` (`0x01`) verifies strictly,
    /// while hybrid/PQ suites fail closed with `SuiteNotActiveYet`. Height-aware
    /// consensus callers should use [`Self::verify_consensus_at_height`] or
    /// [`Self::verify_consensus_with_policy`].
    pub fn verify_consensus(
        &self,
        message: &[u8],
        sig: &TaggedSignature,
    ) -> Result<(), AgilityError> {
        self.verify_consensus_with_policy(message, sig, false)
    }

    /// Verify a tagged signature over `message`, consulting `pq_hybrid_sig_v1` at `height`.
    pub fn verify_consensus_at_height(
        &self,
        message: &[u8],
        sig: &TaggedSignature,
        height: u64,
    ) -> Result<(), AgilityError> {
        self.verify_consensus_with_policy(message, sig, pq_hybrid_sig_v1_active(height))
    }

    /// Verify a tagged signature over `message` with an explicit `pq_hybrid_active` gate.
    ///
    /// - Enforces exact suite match and rejects non-consensus suites (`Secp256k1OffChain`).
    /// - `Ed25519` (`0x01`): strict Ed25519 verification (`verify_strict`).
    /// - `HybridEd25519MlDsa65` (`0x10`) and `HybridEd25519MlDsa87` (`0x11`):
    ///   - Fail closed with `SuiteNotActiveYet` when `pq_hybrid_active == false`.
    ///   - When active, enforce strict dual-verify: fast-fail Ed25519 `verify_strict`
    ///     first, then portable FIPS 204 ML-DSA verify under [`WRFCOIN_MLDSA_CONTEXT`].
    ///     Valid **if and only if both halves verify**.
    /// - Future pure-PQ / SLH-DSA / PQ-WebAuthn suites remain fail-closed until scheduled.
    pub fn verify_consensus_with_policy(
        &self,
        message: &[u8],
        sig: &TaggedSignature,
        pq_hybrid_active: bool,
    ) -> Result<(), AgilityError> {
        if !self.suite.is_consensus_allowed() {
            return Err(AgilityError::SuiteForbiddenInConsensus(self.suite));
        }
        if self.suite != sig.suite {
            return Err(AgilityError::SuiteMismatch {
                pubkey: self.suite,
                signature: sig.suite,
            });
        }
        match self.suite {
            CryptoSuiteId::Ed25519 => {
                let pk = PublicKey::from_bytes(&self.bytes)
                    .map_err(|_| AgilityError::MalformedEd25519)?;
                let ed_sig = Signature::from_bytes(&sig.bytes)
                    .map_err(|_| AgilityError::MalformedEd25519)?;
                if pk.verify(message, &ed_sig) {
                    Ok(())
                } else {
                    Err(AgilityError::VerificationFailed(self.suite))
                }
            },
            CryptoSuiteId::HybridEd25519MlDsa65 => {
                if !pq_hybrid_active {
                    return Err(AgilityError::SuiteNotActiveYet(self.suite));
                }
                // Check 1 (fast fail): strict Ed25519 (~26 us) rejects junk before PQ work.
                let ed_pk = PublicKey::from_bytes(&self.bytes[..ED25519_PUBKEY_LEN])
                    .map_err(|_| AgilityError::MalformedEd25519)?;
                let ed_sig = Signature::from_bytes(&sig.bytes[..ED25519_SIG_LEN])
                    .map_err(|_| AgilityError::MalformedEd25519)?;
                if !ed_pk.verify(message, &ed_sig) {
                    return Err(AgilityError::VerificationFailed(self.suite));
                }
                // Check 2: portable FIPS 204 ML-DSA-65 under WRFCOIN_MLDSA_CONTEXT.
                let pq_pk = MlDsa65PublicKey::from_bytes(&self.bytes[ED25519_PUBKEY_LEN..])
                    .map_err(|_| AgilityError::VerificationFailed(self.suite))?;
                let pq_sig = MlDsa65Signature::from_bytes(&sig.bytes[ED25519_SIG_LEN..])
                    .map_err(|_| AgilityError::VerificationFailed(self.suite))?;
                pq_pk
                    .verify(message, &pq_sig)
                    .map_err(|_| AgilityError::VerificationFailed(self.suite))
            },
            CryptoSuiteId::HybridEd25519MlDsa87 => {
                if !pq_hybrid_active {
                    return Err(AgilityError::SuiteNotActiveYet(self.suite));
                }
                // Check 1 (fast fail): strict Ed25519.
                let ed_pk = PublicKey::from_bytes(&self.bytes[..ED25519_PUBKEY_LEN])
                    .map_err(|_| AgilityError::MalformedEd25519)?;
                let ed_sig = Signature::from_bytes(&sig.bytes[..ED25519_SIG_LEN])
                    .map_err(|_| AgilityError::MalformedEd25519)?;
                if !ed_pk.verify(message, &ed_sig) {
                    return Err(AgilityError::VerificationFailed(self.suite));
                }
                // Check 2: portable FIPS 204 ML-DSA-87 under WRFCOIN_MLDSA_CONTEXT.
                let pq_pk = MlDsa87PublicKey::from_bytes(&self.bytes[ED25519_PUBKEY_LEN..])
                    .map_err(|_| AgilityError::VerificationFailed(self.suite))?;
                let pq_sig = MlDsa87Signature::from_bytes(&sig.bytes[ED25519_SIG_LEN..])
                    .map_err(|_| AgilityError::VerificationFailed(self.suite))?;
                pq_pk
                    .verify(message, &pq_sig)
                    .map_err(|_| AgilityError::VerificationFailed(self.suite))
            },
            other => Err(AgilityError::SuiteNotActiveYet(other)),
        }
    }
}

/// Algorithm-tagged signature (`alg_tag || sig_bytes`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaggedSignature {
    suite: CryptoSuiteId,
    bytes: Vec<u8>,
}

impl Serialize for TaggedSignature {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.to_hex())
        } else {
            serializer.serialize_bytes(&self.to_tagged_bytes())
        }
    }
}

impl<'de> Deserialize<'de> for TaggedSignature {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            Self::from_hex(&s).map_err(serde::de::Error::custom)
        } else {
            struct TaggedBytesVisitor;
            impl<'de> serde::de::Visitor<'de> for TaggedBytesVisitor {
                type Value = TaggedSignature;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("canonical tagged signature bytes (alg_tag || sig_bytes)")
                }

                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                    TaggedSignature::from_tagged_bytes(v).map_err(E::custom)
                }

                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut buf = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(20_000));
                    while let Some(b) = seq.next_element::<u8>()? {
                        buf.push(b);
                    }
                    TaggedSignature::from_tagged_bytes(&buf).map_err(serde::de::Error::custom)
                }
            }
            deserializer.deserialize_bytes(TaggedBytesVisitor)
        }
    }
}

impl TaggedSignature {
    /// Construct and strictly validate a tagged signature.
    pub fn new(suite: CryptoSuiteId, bytes: Vec<u8>) -> Result<Self, AgilityError> {
        suite.validate_signature_len(bytes.len())?;
        Ok(Self { suite, bytes })
    }

    /// Wrap an existing Ed25519 `Signature` as a tagged `0x01` signature.
    pub fn from_ed25519(sig: &Signature) -> Self {
        Self {
            suite: CryptoSuiteId::Ed25519,
            bytes: sig.as_bytes().to_vec(),
        }
    }

    /// Combine an Ed25519 signature and an ML-DSA-65 signature into a canonical
    /// `0x10` (`HybridEd25519MlDsa65`) tagged signature.
    pub fn from_hybrid_ed25519_mldsa65(ed: &Signature, pq: &MlDsa65Signature) -> Self {
        let mut bytes = Vec::with_capacity(ED25519_SIG_LEN + ML_DSA_65_SIG_LEN);
        bytes.extend_from_slice(&ed.as_bytes());
        bytes.extend_from_slice(pq.as_bytes());
        Self {
            suite: CryptoSuiteId::HybridEd25519MlDsa65,
            bytes,
        }
    }

    /// Combine an Ed25519 signature and an ML-DSA-87 signature into a canonical
    /// `0x11` (`HybridEd25519MlDsa87`) tagged signature.
    pub fn from_hybrid_ed25519_mldsa87(ed: &Signature, pq: &MlDsa87Signature) -> Self {
        let mut bytes = Vec::with_capacity(ED25519_SIG_LEN + ML_DSA_87_SIG_LEN);
        bytes.extend_from_slice(&ed.as_bytes());
        bytes.extend_from_slice(pq.as_bytes());
        Self {
            suite: CryptoSuiteId::HybridEd25519MlDsa87,
            bytes,
        }
    }

    /// Decode from canonical wire bytes (`alg_tag || exact_sig_bytes`, no trailing bytes).
    pub fn from_tagged_bytes(raw: &[u8]) -> Result<Self, AgilityError> {
        let (&tag, rest) = raw.split_first().ok_or(AgilityError::EmptyPayload)?;
        let suite = CryptoSuiteId::from_tag(tag)?;
        Self::new(suite, rest.to_vec())
    }

    /// Encode to canonical wire bytes (`alg_tag || sig_bytes`).
    pub fn to_tagged_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + self.bytes.len());
        out.push(self.suite.tag());
        out.extend_from_slice(&self.bytes);
        out
    }

    pub fn from_hex(s: &str) -> Result<Self, AgilityError> {
        let raw =
            hex::decode(s.strip_prefix("0x").unwrap_or(s)).map_err(|_| AgilityError::InvalidHex)?;
        Self::from_tagged_bytes(&raw)
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.to_tagged_bytes())
    }

    pub const fn suite(&self) -> CryptoSuiteId {
        self.suite
    }

    pub fn sig_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Build the canonical suite-bound v3 signing preimage:
/// `b"wrfcoin.sig.v3" || lv(chain_id) || lv(network_id) || genesis_hash[32] || lv(domain_tag) || suite.tag() || canonical_body`.
///
/// Binding `suite.tag()` inside the preimage prevents an attacker from stripping
/// the post-quantum component of a hybrid signature and replaying its Ed25519
/// component under `CryptoSuiteId::Ed25519`.
pub fn tagged_signing_preimage_v3(
    chain_id: &str,
    network_id: &str,
    genesis_hash: &[u8; 32],
    domain_tag: &str,
    suite: CryptoSuiteId,
    canonical_body: &[u8],
) -> Vec<u8> {
    fn push_lv(buf: &mut Vec<u8>, s: &str) {
        let b = s.as_bytes();
        let len = u32::try_from(b.len()).expect("domain string length fits in u32");
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(b);
    }

    let cap = TAGGED_SIG_PREIMAGE_V3_DOMAIN.len()
        + 4
        + chain_id.len()
        + 4
        + network_id.len()
        + 32
        + 4
        + domain_tag.len()
        + 1
        + canonical_body.len();
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(TAGGED_SIG_PREIMAGE_V3_DOMAIN);
    push_lv(&mut out, chain_id);
    push_lv(&mut out, network_id);
    out.extend_from_slice(genesis_hash);
    push_lv(&mut out, domain_tag);
    out.push(suite.tag());
    out.extend_from_slice(canonical_body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::signature::PrivateKey;

    #[test]
    fn reserved_zero_and_unknown_tags_fail_closed() {
        assert_eq!(
            CryptoSuiteId::from_tag(0x00),
            Err(AgilityError::UnknownSuite(0x00))
        );
        assert_eq!(
            CryptoSuiteId::from_tag(0x04),
            Err(AgilityError::UnknownSuite(0x04))
        );
        assert_eq!(
            CryptoSuiteId::from_tag(0xff),
            Err(AgilityError::UnknownSuite(0xff))
        );
        assert_eq!(
            TaggedPublicKey::from_tagged_bytes(&[]),
            Err(AgilityError::EmptyPayload)
        );
        assert_eq!(
            TaggedSignature::from_tagged_bytes(&[]),
            Err(AgilityError::EmptyPayload)
        );
    }

    #[test]
    fn ed25519_tagged_roundtrip_and_strict_verify() {
        let sk = PrivateKey::from_bytes(&[7u8; 32]).unwrap();
        let pk = PublicKey::from_private_key(&sk);
        let tpk = TaggedPublicKey::from_ed25519(&pk);
        assert_eq!(tpk.suite(), CryptoSuiteId::Ed25519);
        assert_eq!(tpk.to_tagged_bytes().len(), 33);
        assert_eq!(
            TaggedPublicKey::from_tagged_bytes(&tpk.to_tagged_bytes()).unwrap(),
            tpk
        );
        assert_eq!(TaggedPublicKey::from_hex(&tpk.to_hex()).unwrap(), tpk);

        // Trailing byte must be rejected.
        let mut trailing = tpk.to_tagged_bytes();
        trailing.push(0x00);
        assert!(matches!(
            TaggedPublicKey::from_tagged_bytes(&trailing),
            Err(AgilityError::InvalidPublicKeyLength { .. })
        ));

        let genesis = [0x55u8; 32];
        let msg = tagged_signing_preimage_v3(
            "888",
            "testnet",
            &genesis,
            "wrfcoin.finality_vote.v1",
            CryptoSuiteId::Ed25519,
            b"body",
        );
        let tsig = TaggedSignature::from_ed25519(&sk.sign(&msg));
        assert_eq!(tsig.to_tagged_bytes().len(), 65);
        assert_eq!(
            TaggedSignature::from_tagged_bytes(&tsig.to_tagged_bytes()).unwrap(),
            tsig
        );

        // Valid signature verifies.
        tpk.verify_consensus(&msg, &tsig).unwrap();

        // Anti-downgrade: preimage built for HybridEd25519MlDsa65 differs from Ed25519 preimage.
        let hybrid_msg = tagged_signing_preimage_v3(
            "888",
            "testnet",
            &genesis,
            "wrfcoin.finality_vote.v1",
            CryptoSuiteId::HybridEd25519MlDsa65,
            b"body",
        );
        assert_ne!(msg, hybrid_msg);
        assert_eq!(
            tpk.verify_consensus(&hybrid_msg, &tsig),
            Err(AgilityError::VerificationFailed(CryptoSuiteId::Ed25519))
        );
    }

    #[test]
    fn hybrid_sizes_key_id_and_addr_v2_domain_separation() {
        let sk = PrivateKey::from_bytes(&[9u8; 32]).unwrap();
        let pk = PublicKey::from_private_key(&sk);
        let tpk_ed = TaggedPublicKey::from_ed25519(&pk);

        // addr_v2 MUST differ from legacy untagged Address::from_public_key.
        assert_ne!(tpk_ed.derive_address_v2(), Address::from_public_key(&pk));

        // Build valid-length HybridEd25519MlDsa65 and HybridEd25519MlDsa87 keys & sigs.
        let mut pk65 = pk.as_bytes().to_vec();
        pk65.resize(ED25519_PUBKEY_LEN + ML_DSA_65_PUBKEY_LEN, 0x42);
        let tpk65 = TaggedPublicKey::new(CryptoSuiteId::HybridEd25519MlDsa65, pk65).unwrap();
        assert_eq!(tpk65.to_tagged_bytes().len(), 1 + 1984);
        assert!(tpk65.suite().is_hybrid());
        assert!(tpk65.suite().disables_classical_only_on_upgrade());
        assert_ne!(tpk65.key_id(), tpk_ed.key_id());
        assert_ne!(tpk65.derive_address_v2(), tpk_ed.derive_address_v2());

        let sig65 = TaggedSignature::new(
            CryptoSuiteId::HybridEd25519MlDsa65,
            vec![0x11u8; ED25519_SIG_LEN + ML_DSA_65_SIG_LEN],
        )
        .unwrap();
        // Stage 1A fails closed until Stage 2 activates the pinned FIPS 204 verifier.
        assert_eq!(
            tpk65.verify_consensus(b"msg", &sig65),
            Err(AgilityError::SuiteNotActiveYet(
                CryptoSuiteId::HybridEd25519MlDsa65
            ))
        );

        // Suite mismatch rejected before verification.
        let tsig_ed = TaggedSignature::from_ed25519(&sk.sign(b"msg"));
        assert_eq!(
            tpk65.verify_consensus(b"msg", &tsig_ed),
            Err(AgilityError::SuiteMismatch {
                pubkey: CryptoSuiteId::HybridEd25519MlDsa65,
                signature: CryptoSuiteId::Ed25519,
            })
        );

        // ML-DSA-87 hybrid lengths (2624 pk, 4691 sig).
        let mut pk87 = pk.as_bytes().to_vec();
        pk87.resize(ED25519_PUBKEY_LEN + ML_DSA_87_PUBKEY_LEN, 0x77);
        let tpk87 = TaggedPublicKey::new(CryptoSuiteId::HybridEd25519MlDsa87, pk87).unwrap();
        assert_eq!(tpk87.to_tagged_bytes().len(), 1 + 2624);
        assert!(tpk87.suite().disables_classical_only_on_upgrade());
    }

    #[test]
    fn secp256k1_is_forbidden_in_consensus() {
        let pk = TaggedPublicKey::new(CryptoSuiteId::Secp256k1OffChain, vec![0x02; 33]).unwrap();
        let sig = TaggedSignature::new(CryptoSuiteId::Secp256k1OffChain, vec![0x01; 64]).unwrap();
        assert!(!CryptoSuiteId::Secp256k1OffChain.is_consensus_allowed());
        assert_eq!(
            pk.verify_consensus(b"msg", &sig),
            Err(AgilityError::SuiteForbiddenInConsensus(
                CryptoSuiteId::Secp256k1OffChain
            ))
        );
    }

    #[test]
    fn classical_suites_do_not_disable_classical_only() {
        assert!(!CryptoSuiteId::Ed25519.disables_classical_only_on_upgrade());
        assert!(!CryptoSuiteId::P256WebAuthn.disables_classical_only_on_upgrade());
        assert!(CryptoSuiteId::MlDsa65.disables_classical_only_on_upgrade());
        assert!(CryptoSuiteId::MlDsa87.disables_classical_only_on_upgrade());
        assert!(CryptoSuiteId::HybridEd25519SlhDsa192s.disables_classical_only_on_upgrade());
        assert!(CryptoSuiteId::HybridP256WebAuthnMlDsa65.disables_classical_only_on_upgrade());
    }

    #[test]
    fn serde_saves_suite_as_tag_byte_and_keys_sigs_as_validated_tagged_bytes() {
        // 1. CryptoSuiteId serializes as its canonical tag byte (NOT enum variant index 0..=8).
        assert_eq!(
            bincode::serialize(&CryptoSuiteId::Ed25519).unwrap(),
            vec![0x01]
        );
        assert_eq!(
            bincode::serialize(&CryptoSuiteId::HybridEd25519MlDsa65).unwrap(),
            vec![0x10]
        );
        assert_eq!(
            bincode::serialize(&CryptoSuiteId::HybridEd25519MlDsa87).unwrap(),
            vec![0x11]
        );
        assert_eq!(
            serde_json::to_string(&CryptoSuiteId::HybridEd25519MlDsa65).unwrap(),
            "16"
        );
        assert_eq!(
            bincode::deserialize::<CryptoSuiteId>(&[0x10]).unwrap(),
            CryptoSuiteId::HybridEd25519MlDsa65
        );
        // Reserved 0x00 and unassigned tag bytes fail closed on decode.
        assert!(bincode::deserialize::<CryptoSuiteId>(&[0x00]).is_err());
        assert!(bincode::deserialize::<CryptoSuiteId>(&[0x04]).is_err());
        assert!(serde_json::from_str::<CryptoSuiteId>("0").is_err());
        assert!(serde_json::from_str::<CryptoSuiteId>("255").is_err());

        // 2. TaggedPublicKey & TaggedSignature bincode payload matches to_tagged_bytes() exactly.
        let sk = PrivateKey::from_bytes(&[11u8; 32]).unwrap();
        let pk = PublicKey::from_private_key(&sk);
        let tpk = TaggedPublicKey::from_ed25519(&pk);
        let tsig = TaggedSignature::from_ed25519(&sk.sign(b"hello"));

        let pk_bin = bincode::serialize(&tpk).unwrap();
        let expected_pk_bytes = tpk.to_tagged_bytes();
        assert_eq!(pk_bin.len(), 8 + expected_pk_bytes.len());
        assert_eq!(
            &pk_bin[..8],
            &(expected_pk_bytes.len() as u64).to_le_bytes()
        );
        assert_eq!(&pk_bin[8..], expected_pk_bytes.as_slice());
        assert_eq!(
            bincode::deserialize::<TaggedPublicKey>(&pk_bin).unwrap(),
            tpk
        );

        let sig_bin = bincode::serialize(&tsig).unwrap();
        let expected_sig_bytes = tsig.to_tagged_bytes();
        assert_eq!(sig_bin.len(), 8 + expected_sig_bytes.len());
        assert_eq!(
            &sig_bin[..8],
            &(expected_sig_bytes.len() as u64).to_le_bytes()
        );
        assert_eq!(&sig_bin[8..], expected_sig_bytes.as_slice());
        assert_eq!(
            bincode::deserialize::<TaggedSignature>(&sig_bin).unwrap(),
            tsig
        );

        // JSON encodes canonical hex of to_tagged_bytes() and round-trips.
        let pk_json = serde_json::to_string(&tpk).unwrap();
        assert_eq!(pk_json, format!("\"{}\"", hex::encode(&expected_pk_bytes)));
        assert_eq!(
            serde_json::from_str::<TaggedPublicKey>(&pk_json).unwrap(),
            tpk
        );

        let sig_json = serde_json::to_string(&tsig).unwrap();
        assert_eq!(
            sig_json,
            format!("\"{}\"", hex::encode(&expected_sig_bytes))
        );
        assert_eq!(
            serde_json::from_str::<TaggedSignature>(&sig_json).unwrap(),
            tsig
        );

        // 3. Deserializing a short key/sig, unknown tag, or trailing byte MUST be rejected
        // (cannot bypass length checks or panic ed25519_component()).
        let short_pk_raw = vec![0x01u8, 0xaa, 0xbb, 0xcc]; // Ed25519 tag + only 3 bytes
        let short_pk_bin = bincode::serialize(&short_pk_raw).unwrap();
        assert!(bincode::deserialize::<TaggedPublicKey>(&short_pk_bin).is_err());
        assert!(serde_json::from_str::<TaggedPublicKey>("\"01aabbcc\"").is_err());

        let short_sig_raw = vec![0x01u8; 10];
        let short_sig_bin = bincode::serialize(&short_sig_raw).unwrap();
        assert!(bincode::deserialize::<TaggedSignature>(&short_sig_bin).is_err());
        assert!(serde_json::from_str::<TaggedSignature>("\"01010101\"").is_err());

        let mut trailing_pk_raw = tpk.to_tagged_bytes();
        trailing_pk_raw.push(0x00);
        let trailing_pk_bin = bincode::serialize(&trailing_pk_raw).unwrap();
        assert!(bincode::deserialize::<TaggedPublicKey>(&trailing_pk_bin).is_err());

        let zero_tag_raw = vec![0x00u8; 33];
        let zero_tag_bin = bincode::serialize(&zero_tag_raw).unwrap();
        assert!(bincode::deserialize::<TaggedPublicKey>(&zero_tag_bin).is_err());
    }
}
