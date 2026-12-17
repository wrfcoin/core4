//! Algorithm-tagged BFT finality gadget (`bft_finality_v1`).
//!
//! Uses `#245`'s canonical `CryptoSuiteId`, `TaggedPublicKey`, `TaggedSignature`,
//! `KeyId`, and `tagged_signing_preimage_v3` from day one so BFT finality never
//! requires a second migration when post-quantum hybrid suites (`0x10`/`0x11`)
//! activate in Stage 2.
//!
//! Key guarantees:
//! - Strict `> 2/3` integer supermajority (`accumulated * 3 > total * 2`).
//! - Chain-, network-, genesis-, suite-, epoch-, and committee-bound v3 vote
//!   preimages pre-hashed to 32 bytes (`SHA3-256`) for YubiKey PIV 9A
//!   `CKM_EDDSA` compatibility.
//! - 32-byte `KeyId` voter references on the wire (keeps 3-voter and 50-voter
//!   hybrid PQ certificates well inside existing 64 KiB / 256 KiB P2P limits).
//! - Classical-only downgrade lock: if a validator's committee key is a hybrid
//!   or post-quantum suite (`suite.disables_classical_only_on_upgrade()`), any
//!   classical-only vote signature is unconditionally refused.
//! - Deterministic certificate vote ordering (sorted by `voter_key_id`),
//!   equivocation detection, bounded auto-pruning, and fail-closed bounded
//!   bincode framing (`BFT_WIRE_VERSION_V2 = 0x02`).

use bincode::Options;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use std::collections::BTreeMap;
use wrfcoin_shared_protocol::consensus::finality::{
    FinalitySignal, FinalitySignalSender, emit_finality_signal,
};
use wrfcoin_shared_protocol::consensus::producer_set::ProducerSetChange;
use wrfcoin_shared_protocol::consensus::validator_set::{
    TaggedValidatorSetEntry, canonical_tagged_validator_set_hash,
    tagged_validators_from_producer_set,
};
use wrfcoin_shared_protocol::crypto::agility::{
    AgilityError, CryptoSuiteId, KeyId, TaggedPublicKey, TaggedSignature,
    tagged_signing_preimage_v3,
};

use super::bft_finality::FinalityEvent;

/// Wire-format discriminator byte for algorithm-tagged BFT votes & certificates.
pub const BFT_WIRE_VERSION_V2: u8 = 0x02;

/// Canonical domain tag folded into `tagged_signing_preimage_v3` for v2 BFT votes.
pub const FINALITY_VOTE_V3_DOMAIN_TAG: &str = "wrfcoin.finality_vote.v3";

/// Maximum wire size of one serialized [`TaggedFinalityVote`] (matches P2P `FinalityVote` cap).
pub const MAX_TAGGED_FINALITY_VOTE_WIRE_BYTES: usize = 65_536;

/// Maximum wire size of one serialized [`TaggedFinalityCertificate`] (matches P2P `FinalityCertificate` cap).
pub const MAX_TAGGED_FINALITY_CERT_WIRE_BYTES: usize = 262_144;

/// Default maximum heights ahead of `max(finalized_height, reference_height)`
/// accepted by [`TaggedBftFinalityGadget::submit_vote_verified`]. Prevents a
/// faulty committee member from exhausting memory with far-future signed votes.
pub const DEFAULT_MAX_FUTURE_VOTE_WINDOW: u64 = 256;

/// Maximum retained [`TaggedEquivocationEvidence`] records per gadget instance.
pub const MAX_RETAINED_EQUIVOCATIONS: usize = 64;

const PRUNE_LAG_MULTIPLIER: u64 = 2;
const MIN_PRUNE_LAG: u64 = 64;

fn wire_codec(limit: usize) -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .reject_trailing_bytes()
        .with_limit(limit as u64)
}

/// Chain instance scope committed into every [`TaggedFinalityVote`] signing digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedFinalityScope {
    pub chain_id: String,
    pub network_id: String,
    pub genesis_hash: [u8; 32],
}

impl TaggedFinalityScope {
    pub fn new(
        chain_id: impl Into<String>,
        network_id: impl Into<String>,
        genesis_hash: [u8; 32],
    ) -> Self {
        Self {
            chain_id: chain_id.into(),
            network_id: network_id.into(),
            genesis_hash,
        }
    }
}

/// One validator in an algorithm-tagged finality committee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedFinalityValidator {
    /// Stable operator / validator identifier.
    pub id: String,
    /// Positive stake weight used for strict `> 2/3` supermajority math.
    pub stake_weight: u64,
    /// Canonical algorithm-tagged public key (`alg_tag || key_bytes`).
    pub public_key: TaggedPublicKey,
}

impl TaggedFinalityValidator {
    pub fn new(id: impl Into<String>, stake_weight: u64, public_key: TaggedPublicKey) -> Self {
        Self {
            id: id.into(),
            stake_weight,
            public_key,
        }
    }

    /// Canonical 32-byte key identifier carried on the wire in votes.
    pub fn key_id(&self) -> KeyId {
        self.public_key.key_id()
    }

    /// Cryptographic suite required for this validator's votes.
    pub const fn suite(&self) -> CryptoSuiteId {
        self.public_key.suite()
    }
}

/// Canonical 32-byte committee identity hash over a slice of [`TaggedFinalityValidator`]s.
pub fn compute_tagged_validator_set_hash(validators: &[TaggedFinalityValidator]) -> [u8; 32] {
    let hash = canonical_tagged_validator_set_hash(
        // determinism-ok: canonical_tagged_validator_set_hash sorts entries by id before hashing
        validators.iter().map(|v| TaggedValidatorSetEntry {
            id: &v.id,
            stake_weight: v.stake_weight,
            public_key: &v.public_key,
        }),
    );
    *hash.as_bytes()
}

/// Build the canonical 32-byte `SHA3-256` signing digest for a [`TaggedFinalityVote`].
///
/// Pre-hashing the suite-bound v3 preimage to 32 bytes matches
/// `block_producer_signing_digest` so YubiKey PIV 9A `CKM_EDDSA` tokens can sign
/// finality votes without exceeding their ~1 KiB input limit while still binding
/// `chain_id`, `network_id`, `genesis_hash`, domain tag, `CryptoSuiteId`,
/// `epoch`, `validator_set_hash`, `block_height`, `block_hash`, and `voter_key_id`.
pub fn finality_vote_signing_digest_v3(
    scope: &TaggedFinalityScope,
    suite: CryptoSuiteId,
    block_hash: [u8; 32],
    block_height: u64,
    epoch: u64,
    validator_set_hash: [u8; 32],
    voter_key_id: KeyId,
) -> [u8; 32] {
    let mut canonical_body = Vec::with_capacity(32 + 8 + 8 + 32 + 32);
    canonical_body.extend_from_slice(&block_hash);
    canonical_body.extend_from_slice(&block_height.to_le_bytes());
    canonical_body.extend_from_slice(&epoch.to_le_bytes());
    canonical_body.extend_from_slice(&validator_set_hash);
    canonical_body.extend_from_slice(voter_key_id.as_bytes());

    let preimage = tagged_signing_preimage_v3(
        &scope.chain_id,
        &scope.network_id,
        &scope.genesis_hash,
        FINALITY_VOTE_V3_DOMAIN_TAG,
        suite,
        &canonical_body,
    );
    let digest = Sha3_256::digest(&preimage);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// An algorithm-tagged BFT finality vote carried inside `WrfcoinMessage::FinalityVote`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedFinalityVote {
    /// Wire discriminator: must equal [`BFT_WIRE_VERSION_V2`] (`0x02`).
    pub version: u8,
    pub block_hash: [u8; 32],
    pub block_height: u64,
    pub epoch: u64,
    pub validator_set_hash: [u8; 32],
    /// 32-byte `KeyId` referencing the voter's key in the active committee.
    pub voter_key_id: KeyId,
    /// Algorithm-tagged signature (`alg_tag || sig_bytes`).
    pub signature: TaggedSignature,
}

impl TaggedFinalityVote {
    /// Compute the 32-byte signing digest this vote commits to under `scope`.
    pub fn signing_digest(&self, scope: &TaggedFinalityScope) -> [u8; 32] {
        finality_vote_signing_digest_v3(
            scope,
            self.signature.suite(),
            self.block_hash,
            self.block_height,
            self.epoch,
            self.validator_set_hash,
            self.voter_key_id,
        )
    }

    /// Encode to canonical bounded wire bytes.
    pub fn to_wire(&self) -> Result<Vec<u8>, TaggedBftError> {
        if self.version != BFT_WIRE_VERSION_V2 {
            return Err(TaggedBftError::UnsupportedWireVersion(self.version));
        }
        wire_codec(MAX_TAGGED_FINALITY_VOTE_WIRE_BYTES)
            .serialize(self)
            .map_err(|_| TaggedBftError::MalformedWirePayload)
    }

    /// Decode from bounded wire bytes, enforcing [`BFT_WIRE_VERSION_V2`] and exact suite lengths.
    pub fn from_wire(bytes: &[u8]) -> Result<Self, TaggedBftError> {
        if bytes.is_empty() || bytes.len() > MAX_TAGGED_FINALITY_VOTE_WIRE_BYTES {
            return Err(TaggedBftError::MalformedWirePayload);
        }
        let vote: Self = wire_codec(MAX_TAGGED_FINALITY_VOTE_WIRE_BYTES)
            .deserialize(bytes)
            .map_err(|_| TaggedBftError::MalformedWirePayload)?;
        if vote.version != BFT_WIRE_VERSION_V2 {
            return Err(TaggedBftError::UnsupportedWireVersion(vote.version));
        }
        Ok(vote)
    }
}

/// An algorithm-tagged BFT finality certificate carried inside `WrfcoinMessage::FinalityCertificate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedFinalityCertificate {
    /// Wire discriminator: must equal [`BFT_WIRE_VERSION_V2`] (`0x02`).
    pub version: u8,
    pub block_hash: [u8; 32],
    pub block_height: u64,
    pub epoch: u64,
    pub validator_set_hash: [u8; 32],
    /// Deterministically sorted by `voter_key_id`.
    pub votes: Vec<TaggedFinalityVote>,
    pub total_vote_weight: u128,
    pub total_validator_weight: u128,
}

impl TaggedFinalityCertificate {
    /// Encode to canonical bounded wire bytes.
    pub fn to_wire(&self) -> Result<Vec<u8>, TaggedBftError> {
        if self.version != BFT_WIRE_VERSION_V2 {
            return Err(TaggedBftError::UnsupportedWireVersion(self.version));
        }
        wire_codec(MAX_TAGGED_FINALITY_CERT_WIRE_BYTES)
            .serialize(self)
            .map_err(|_| TaggedBftError::MalformedWirePayload)
    }

    /// Decode from bounded wire bytes, enforcing [`BFT_WIRE_VERSION_V2`].
    pub fn from_wire(bytes: &[u8]) -> Result<Self, TaggedBftError> {
        if bytes.is_empty() || bytes.len() > MAX_TAGGED_FINALITY_CERT_WIRE_BYTES {
            return Err(TaggedBftError::MalformedWirePayload);
        }
        let cert: Self = wire_codec(MAX_TAGGED_FINALITY_CERT_WIRE_BYTES)
            .deserialize(bytes)
            .map_err(|_| TaggedBftError::MalformedWirePayload)?;
        if cert.version != BFT_WIRE_VERSION_V2 {
            return Err(TaggedBftError::UnsupportedWireVersion(cert.version));
        }
        Ok(cert)
    }
}

/// Cryptographically verified double-vote proof captured when a validator signs
/// two conflicting blocks at the same height.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedEquivocationEvidence {
    pub validator_id: String,
    pub voter_key_id: KeyId,
    pub block_height: u64,
    pub first_vote: TaggedFinalityVote,
    pub second_vote: TaggedFinalityVote,
}

/// Errors produced by [`TaggedBftFinalityGadget`] and tagged wire framing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TaggedBftError {
    #[error("validator set must not be empty")]
    EmptyCommittee,
    #[error("invalid validator entry: {0}")]
    InvalidCommitteeMember(String),
    #[error("unsupported tagged BFT wire version: 0x{0:02x}")]
    UnsupportedWireVersion(u8),
    #[error("malformed or oversized tagged BFT wire payload")]
    MalformedWirePayload,
    #[error("unknown voter KeyId: {0}")]
    UnknownVoter(String),
    #[error(
        "vote for voter {voter_key_id} targets wrong committee (epoch {vote_epoch}/set {vote_set_hash} vs active epoch {active_epoch}/set {active_set_hash})"
    )]
    WrongCommittee {
        voter_key_id: String,
        vote_epoch: u64,
        vote_set_hash: String,
        active_epoch: u64,
        active_set_hash: String,
    },
    #[error(
        "classical-only vote suite {got:?} rejected for validator {validator_id} upgraded to {required:?}"
    )]
    ClassicalOnlyDisabledByUpgrade {
        validator_id: String,
        required: CryptoSuiteId,
        got: CryptoSuiteId,
    },
    #[error("vote suite mismatch for validator {validator_id}: expected {expected:?}, got {got:?}")]
    SuiteMismatch {
        validator_id: String,
        expected: CryptoSuiteId,
        got: CryptoSuiteId,
    },
    #[error("crypto suite {0:?} is forbidden on consensus BFT paths")]
    SuiteForbiddenInConsensus(CryptoSuiteId),
    #[error("crypto suite {0:?} verifier is not active yet")]
    SuiteNotActiveYet(CryptoSuiteId),
    #[error("invalid vote signature for validator {0}")]
    InvalidSignature(String),
    #[error("block at height {0} is already finalized")]
    AlreadyFinalized(u64),
    #[error(
        "vote height {block_height} exceeds accepted future window (max allowed {max_allowed})"
    )]
    HeightTooFarAhead {
        block_height: u64,
        max_allowed: u64,
    },
    #[error("equivocation by validator {validator_id} at height {block_height}")]
    Equivocation {
        validator_id: String,
        block_height: u64,
    },
    #[error("invalid tagged finality certificate: {0}")]
    InvalidCertificate(String),
}

#[derive(Debug, Clone)]
struct TaggedBlockVotes {
    block_hash: [u8; 32],
    votes: BTreeMap<KeyId, TaggedFinalityVote>,
    accumulated_weight: u128,
    finalized: bool,
}

impl TaggedBlockVotes {
    fn new(block_hash: [u8; 32]) -> Self {
        Self {
            block_hash,
            votes: BTreeMap::new(),
            accumulated_weight: 0,
            finalized: false,
        }
    }
}

/// Algorithm-tagged BFT finality gadget enforcing strict `> 2/3` supermajority
/// over a chain-, epoch-, and suite-bound validator committee.
#[derive(Debug)]
pub struct TaggedBftFinalityGadget {
    scope: TaggedFinalityScope,
    validators_by_key_id: FxHashMap<KeyId, TaggedFinalityValidator>,
    ordered_validators: Vec<TaggedFinalityValidator>,
    total_weight: u128,
    epoch: u64,
    validator_set_hash: [u8; 32],
    votes_by_height: FxHashMap<u64, Vec<TaggedBlockVotes>>,
    voter_height_votes: FxHashMap<(KeyId, u64), [u8; 32]>,
    finalized_height: u64,
    /// Local chain tip reference used with `finalized_height` to anchor the
    /// future-vote anti-OOM window when `finalized_height` is still 0 or lagging.
    reference_height: u64,
    max_future_vote_window: u64,
    finality_sink: Option<FinalitySignalSender>,
    last_certificate: Option<TaggedFinalityCertificate>,
    equivocations: Vec<TaggedEquivocationEvidence>,
}

impl TaggedBftFinalityGadget {
    /// Construct a new gadget for `(scope, epoch, validators)`.
    ///
    /// Rejects empty committees, zero stake weights, empty/duplicate ids,
    /// duplicate `KeyId`s, and non-consensus suites (`Secp256k1OffChain`).
    pub fn new(
        scope: TaggedFinalityScope,
        epoch: u64,
        mut validators: Vec<TaggedFinalityValidator>,
    ) -> Result<Self, TaggedBftError> {
        if validators.is_empty() {
            return Err(TaggedBftError::EmptyCommittee);
        }
        validators.sort_by(|a, b| a.id.cmp(&b.id));

        let mut total_weight: u128 = 0;
        let mut by_key_id: FxHashMap<KeyId, TaggedFinalityValidator> = FxHashMap::default();
        let mut seen_ids = std::collections::BTreeSet::new();
        for v in &validators {
            if v.id.trim().is_empty() {
                return Err(TaggedBftError::InvalidCommitteeMember(
                    "validator id must not be empty".into(),
                ));
            }
            if v.stake_weight == 0 {
                return Err(TaggedBftError::InvalidCommitteeMember(format!(
                    "validator {} has zero stake weight",
                    v.id
                )));
            }
            if !v.public_key.suite().is_consensus_allowed() {
                return Err(TaggedBftError::SuiteForbiddenInConsensus(
                    v.public_key.suite(),
                ));
            }
            if !seen_ids.insert(v.id.clone()) {
                return Err(TaggedBftError::InvalidCommitteeMember(format!(
                    "duplicate validator id {}",
                    v.id
                )));
            }
            let key_id = v.key_id();
            if by_key_id.contains_key(&key_id) {
                return Err(TaggedBftError::InvalidCommitteeMember(format!(
                    "duplicate validator KeyId {}",
                    key_id.to_hex()
                )));
            }
            total_weight = total_weight.checked_add(u128::from(v.stake_weight)).ok_or_else(|| {
                TaggedBftError::InvalidCommitteeMember("total stake weight overflow".into())
            })?;
            by_key_id.insert(key_id, v.clone());
        }

        let validator_set_hash = compute_tagged_validator_set_hash(&validators);
        Ok(Self {
            scope,
            validators_by_key_id: by_key_id,
            ordered_validators: validators,
            total_weight,
            epoch,
            validator_set_hash,
            votes_by_height: FxHashMap::default(),
            voter_height_votes: FxHashMap::default(),
            finalized_height: 0,
            reference_height: 0,
            max_future_vote_window: DEFAULT_MAX_FUTURE_VOTE_WINDOW,
            finality_sink: None,
            last_certificate: None,
            equivocations: Vec::new(),
        })
    }

    /// Construct a gadget directly from an on-chain [`ProducerSetChange`],
    /// assigning equal weight (`DEFAULT_PRODUCER_FINALITY_WEIGHT`) to every
    /// active producer and adopting `producer_set.epoch`.
    pub fn from_producer_set(
        scope: TaggedFinalityScope,
        producer_set: &ProducerSetChange,
        sink: Option<FinalitySignalSender>,
    ) -> Result<Self, TaggedBftError> {
        let derived = tagged_validators_from_producer_set(producer_set)
            .map_err(|e| TaggedBftError::InvalidCommitteeMember(e.to_string()))?;
        let validators = derived
            .into_iter()
            .map(|(id, weight, pk)| TaggedFinalityValidator::new(id, weight, pk))
            .collect();
        let mut gadget = Self::new(scope, producer_set.epoch, validators)?;
        gadget.finality_sink = sink;
        Ok(gadget)
    }

    pub fn with_finality_sink(mut self, sink: FinalitySignalSender) -> Self {
        self.finality_sink = Some(sink);
        self
    }

    pub fn with_max_future_vote_window(mut self, window: u64) -> Self {
        self.max_future_vote_window = window.max(1);
        self
    }

    /// Monotonically advance the reference height (e.g. local canonical tip)
    /// used to bound the future-vote anti-OOM window.
    pub fn set_reference_height(&mut self, height: u64) {
        if height > self.reference_height {
            self.reference_height = height;
        }
    }

    /// Maximum height accepted for incoming votes right now.
    pub fn max_accepted_vote_height(&self) -> u64 {
        self.finalized_height
            .max(self.reference_height)
            .saturating_add(self.max_future_vote_window)
    }

    /// Retained cryptographically verified equivocation proofs.
    pub fn equivocations(&self) -> &[TaggedEquivocationEvidence] {
        &self.equivocations
    }

    /// Drain retained equivocation proofs for operator persistence/logging.
    pub fn take_equivocations(&mut self) -> Vec<TaggedEquivocationEvidence> {
        std::mem::take(&mut self.equivocations)
    }

    pub fn scope(&self) -> &TaggedFinalityScope {
        &self.scope
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn validator_set_hash(&self) -> [u8; 32] {
        self.validator_set_hash
    }

    pub fn total_weight(&self) -> u128 {
        self.total_weight
    }

    pub fn validator_count(&self) -> usize {
        self.ordered_validators.len()
    }

    pub fn finalized_height(&self) -> u64 {
        self.finalized_height
    }

    pub fn last_certificate(&self) -> Option<&TaggedFinalityCertificate> {
        self.last_certificate.as_ref()
    }

    /// Truthful validator participation in basis points (`0..=10_000`) derived
    /// from the most recently accepted certificate (0 before any certificate).
    /// Pure integer so consensus code stays free of floating-point arithmetic.
    pub fn participation_bps(&self) -> u16 {
        let Some(cert) = &self.last_certificate else {
            return 0;
        };
        let total = self.ordered_validators.len() as u64;
        if total == 0 {
            return 0;
        }
        let num = (cert.votes.len() as u64).saturating_mul(10_000);
        (num / total).min(10_000) as u16
    }

    /// Lookup a committee validator by 32-byte `KeyId`.
    pub fn validator_by_key_id(&self, key_id: &KeyId) -> Option<&TaggedFinalityValidator> {
        self.validators_by_key_id.get(key_id)
    }

    /// Strict `> 2/3` supermajority predicate (`accumulated * 3 > total * 2`).
    pub const fn is_supermajority(accumulated: u128, total: u128) -> bool {
        accumulated.saturating_mul(3) > total.saturating_mul(2)
    }

    /// Minimum stake weight required to strictly exceed `2/3` of total weight.
    pub const fn required_weight(&self) -> u128 {
        (self.total_weight * 2 / 3) + 1
    }

    /// Build the canonical 32-byte signing digest for a vote under this gadget's
    /// scope, epoch, and committee hash.
    pub fn signing_digest_for(
        &self,
        suite: CryptoSuiteId,
        block_hash: [u8; 32],
        block_height: u64,
        voter_key_id: KeyId,
    ) -> [u8; 32] {
        finality_vote_signing_digest_v3(
            &self.scope,
            suite,
            block_hash,
            block_height,
            self.epoch,
            self.validator_set_hash,
            voter_key_id,
        )
    }

    /// Cryptographically verify and accumulate one [`TaggedFinalityVote`].
    ///
    /// Cheap structural, finalized-height, future-window, committee, suite, and
    /// same-block duplicate checks run **before** signature verification so stale,
    /// duplicate, or out-of-window packets never burn Ed25519/ML-DSA CPU.
    /// Conflicting votes at the same height still verify their signature first
    /// so an unauthenticated spoof cannot synthesize false equivocation evidence.
    pub fn submit_vote_verified(
        &mut self,
        vote: TaggedFinalityVote,
    ) -> Result<FinalityEvent, TaggedBftError> {
        if vote.version != BFT_WIRE_VERSION_V2 {
            return Err(TaggedBftError::UnsupportedWireVersion(vote.version));
        }
        if vote.block_height <= self.finalized_height && self.finalized_height > 0 {
            return Err(TaggedBftError::AlreadyFinalized(vote.block_height));
        }
        let max_allowed = self.max_accepted_vote_height();
        if vote.block_height > max_allowed {
            return Err(TaggedBftError::HeightTooFarAhead {
                block_height: vote.block_height,
                max_allowed,
            });
        }
        if vote.epoch != self.epoch || vote.validator_set_hash != self.validator_set_hash {
            return Err(TaggedBftError::WrongCommittee {
                voter_key_id: vote.voter_key_id.to_hex(),
                vote_epoch: vote.epoch,
                vote_set_hash: hex::encode(vote.validator_set_hash),
                active_epoch: self.epoch,
                active_set_hash: hex::encode(self.validator_set_hash),
            });
        }

        let validator = self
            .validators_by_key_id
            .get(&vote.voter_key_id)
            .ok_or_else(|| TaggedBftError::UnknownVoter(vote.voter_key_id.to_hex()))?
            .clone();

        let required_suite = validator.suite();
        let sig_suite = vote.signature.suite();
        if !sig_suite.is_consensus_allowed() {
            return Err(TaggedBftError::SuiteForbiddenInConsensus(sig_suite));
        }
        if required_suite.disables_classical_only_on_upgrade() && !sig_suite.is_post_quantum() {
            return Err(TaggedBftError::ClassicalOnlyDisabledByUpgrade {
                validator_id: validator.id,
                required: required_suite,
                got: sig_suite,
            });
        }
        if sig_suite != required_suite {
            return Err(TaggedBftError::SuiteMismatch {
                validator_id: validator.id,
                expected: required_suite,
                got: sig_suite,
            });
        }

        // Fast-path duplicate same-block vote before signature verification.
        let height_key = (vote.voter_key_id, vote.block_height);
        if let Some(prev_hash) = self.voter_height_votes.get(&height_key) {
            if *prev_hash == vote.block_hash {
                return Ok(FinalityEvent::DuplicateVoteRejected {
                    block_hash: vote.block_hash,
                    block_height: vote.block_height,
                    validator_id: validator.id,
                });
            }
        }

        let digest = self.signing_digest_for(
            required_suite,
            vote.block_hash,
            vote.block_height,
            vote.voter_key_id,
        );
        validator
            .public_key
            .verify_consensus_at_height(&digest, &vote.signature, vote.block_height)
            .map_err(|err| match err {
                AgilityError::SuiteForbiddenInConsensus(s) => {
                    TaggedBftError::SuiteForbiddenInConsensus(s)
                },
                AgilityError::SuiteNotActiveYet(s) => TaggedBftError::SuiteNotActiveYet(s),
                _ => TaggedBftError::InvalidSignature(validator.id.clone()),
            })?;

        // Verified conflicting vote at same height -> record cryptographic equivocation proof.
        if let Some(&prev_hash) = self.voter_height_votes.get(&height_key) {
            if prev_hash != vote.block_hash {
                if self.equivocations.len() < MAX_RETAINED_EQUIVOCATIONS {
                    if let Some(first_vote) = self
                        .votes_by_height
                        .get(&vote.block_height)
                        .and_then(|entries| entries.iter().find(|bv| bv.block_hash == prev_hash))
                        .and_then(|bv| bv.votes.get(&vote.voter_key_id))
                        .cloned()
                    {
                        self.equivocations.push(TaggedEquivocationEvidence {
                            validator_id: validator.id.clone(),
                            voter_key_id: vote.voter_key_id,
                            block_height: vote.block_height,
                            first_vote,
                            second_vote: vote.clone(),
                        });
                    }
                }
                return Err(TaggedBftError::Equivocation {
                    validator_id: validator.id,
                    block_height: vote.block_height,
                });
            }
        }

        self.voter_height_votes.insert(height_key, vote.block_hash);
        let height_entries = self.votes_by_height.entry(vote.block_height).or_default();
        let block_votes = if let Some(existing) = height_entries
            .iter_mut()
            .find(|bv| bv.block_hash == vote.block_hash)
        {
            existing
        } else {
            height_entries.push(TaggedBlockVotes::new(vote.block_hash));
            height_entries
                .last_mut()
                .expect("just pushed TaggedBlockVotes entry")
        };

        block_votes.votes.insert(vote.voter_key_id, vote.clone());
        block_votes.accumulated_weight = block_votes
            .accumulated_weight
            .saturating_add(u128::from(validator.stake_weight));

        if !block_votes.finalized
            && Self::is_supermajority(block_votes.accumulated_weight, self.total_weight)
        {
            block_votes.finalized = true;
            if vote.block_height > self.finalized_height {
                self.finalized_height = vote.block_height;
            }

            let total_vote_weight = block_votes.accumulated_weight;
            let voter_count = block_votes.votes.len();
            // BTreeMap<KeyId, _> iterates in deterministic canonical KeyId order.
            let votes_sorted: Vec<TaggedFinalityVote> =
                block_votes.votes.values().cloned().collect();

            self.last_certificate = Some(TaggedFinalityCertificate {
                version: BFT_WIRE_VERSION_V2,
                block_hash: vote.block_hash,
                block_height: vote.block_height,
                epoch: self.epoch,
                validator_set_hash: self.validator_set_hash,
                votes: votes_sorted,
                total_vote_weight,
                total_validator_weight: self.total_weight,
            });

            if let Some(watermark) = self.prune_watermark() {
                self.prune_below(watermark);
            }

            if let Some(sink) = &self.finality_sink {
                emit_finality_signal(
                    sink,
                    FinalitySignal::new(vote.block_height, vote.block_hash, "bft-gadget-v2"),
                );
            }

            return Ok(FinalityEvent::BlockFinalized {
                block_hash: vote.block_hash,
                block_height: vote.block_height,
                total_vote_weight,
                total_validator_weight: self.total_weight,
                voter_count,
            });
        }

        Ok(FinalityEvent::VoteReceived {
            block_hash: vote.block_hash,
            block_height: vote.block_height,
            validator_id: validator.id,
            vote_count: block_votes.votes.len(),
            accumulated_weight: block_votes.accumulated_weight,
            required_weight: self.required_weight(),
        })
    }

    /// Verify a gossiped [`TaggedFinalityCertificate`] without mutating `self`.
    pub fn validate_certificate(
        &self,
        cert: &TaggedFinalityCertificate,
    ) -> Result<(), TaggedBftError> {
        if cert.version != BFT_WIRE_VERSION_V2 {
            return Err(TaggedBftError::UnsupportedWireVersion(cert.version));
        }
        if cert.block_height <= self.finalized_height && self.finalized_height > 0 {
            return Err(TaggedBftError::AlreadyFinalized(cert.block_height));
        }
        if cert.epoch != self.epoch || cert.validator_set_hash != self.validator_set_hash {
            return Err(TaggedBftError::InvalidCertificate(format!(
                "committee mismatch: cert epoch {}/set {} vs active epoch {}/set {}",
                cert.epoch,
                hex::encode(cert.validator_set_hash),
                self.epoch,
                hex::encode(self.validator_set_hash),
            )));
        }
        if cert.total_validator_weight != self.total_weight {
            return Err(TaggedBftError::InvalidCertificate(format!(
                "reported total validator weight {} does not match local set {}",
                cert.total_validator_weight, self.total_weight
            )));
        }
        let max_votes = self.ordered_validators.len();
        if cert.votes.len() > max_votes {
            return Err(TaggedBftError::InvalidCertificate(format!(
                "certificate carries {} votes for committee of {} members",
                cert.votes.len(),
                max_votes
            )));
        }

        let mut replay = Self::new(
            self.scope.clone(),
            self.epoch,
            self.ordered_validators.clone(),
        )?;
        replay.set_reference_height(cert.block_height);
        let mut finalized_weight = None;
        let mut finalized_voter_count = None;

        for vote in &cert.votes {
            if vote.block_height != cert.block_height || vote.block_hash != cert.block_hash {
                return Err(TaggedBftError::InvalidCertificate(
                    "certificate contains vote for mismatched height or block hash".into(),
                ));
            }
            if let FinalityEvent::BlockFinalized {
                total_vote_weight,
                voter_count,
                ..
            } = replay.submit_vote_verified(vote.clone())?
            {
                finalized_weight = Some(total_vote_weight);
                finalized_voter_count = Some(voter_count);
            }
        }

        let Some(verified_weight) = finalized_weight else {
            return Err(TaggedBftError::InvalidCertificate(format!(
                "certificate weight {} is below required quorum {}",
                cert.total_vote_weight,
                replay.required_weight()
            )));
        };
        if cert.total_vote_weight != verified_weight {
            return Err(TaggedBftError::InvalidCertificate(format!(
                "reported vote weight {} does not match verified weight {}",
                cert.total_vote_weight, verified_weight
            )));
        }
        if finalized_voter_count != Some(cert.votes.len()) {
            return Err(TaggedBftError::InvalidCertificate(format!(
                "certificate carries {} votes but finalized after {} verified votes",
                cert.votes.len(),
                finalized_voter_count.unwrap_or_default()
            )));
        }
        Ok(())
    }

    pub fn is_finalized(&self, block_height: u64) -> bool {
        self.votes_by_height
            .get(&block_height)
            .is_some_and(|entries| entries.iter().any(|bv| bv.finalized))
    }

    fn prune_watermark(&self) -> Option<u64> {
        let lag = (self.ordered_validators.len() as u64)
            .saturating_mul(PRUNE_LAG_MULTIPLIER)
            .max(MIN_PRUNE_LAG);
        let cutoff = self.finalized_height.saturating_sub(lag);
        if cutoff == 0 { None } else { Some(cutoff - 1) }
    }

    /// Prune vote/equivocation maps strictly for already-finalized heights.
    pub fn prune_below(&mut self, height: u64) {
        let safe_ceiling = height.min(self.finalized_height);
        self.votes_by_height.retain(|&h, _| h > safe_ceiling);
        self.voter_height_votes
            .retain(|&(_, h), _| h > safe_ceiling);
    }
}
