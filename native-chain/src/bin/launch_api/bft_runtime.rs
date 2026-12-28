//! Algorithm-tagged BFT finality runtime (`bft_finality_v1`, Slice 2).
//!
//! Coordinates three runtime responsibilities once `ConsensusFeature::BftFinalityV1`
//! is active at the canonical chain height:
//! 1. Derive & refresh [`TaggedBftFinalityGadget`] directly from on-chain
//!    `State::producer_set_history` (no duplicate validator config or `.env` drift).
//! 2. Cast one signed [`TaggedFinalityVote`] per canonical block height using the
//!    node's existing `producer_signer`, durably persisting `META_BFT_LAST_VOTED`
//!    **before** signing/broadcasting so a crash-restart can never self-equivocate.
//! 3. Ingest inbound `BFT_WIRE_VERSION_V2` (`0x02`) votes and certificates from
//!    P2P gossip, surface verified equivocation proofs, advance `finalized_height`
//!    via `FinalitySignal`, and publish truthful `validator_participation_rate`.
//!
//! While `ConsensusFeature::BftFinalityV1` is unscheduled / inactive at the
//! current height, every entrypoint returns immediately with zero votes signed,
//! zero P2P messages sent, and zero finality signals emitted.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::RwLock;
use wrfcoin_consensus_engines::{
    BFT_WIRE_VERSION_V2, FinalityEvent, TaggedBftError, TaggedBftFinalityGadget,
    TaggedEquivocationEvidence, TaggedFinalityCertificate, TaggedFinalityScope,
    TaggedFinalityVote,
};
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::consensus::finality::{
    FinalitySignal, FinalitySignalSender, emit_finality_signal,
};
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, TaggedPublicKey, TaggedSignature,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{ConsensusFeature, feature_active};
use wrfcoin_shared_protocol::crypto::signer::{BlockSigner, HybridCompositeSigner};
use wrfcoin_shared_protocol::monitoring::CORE_METRICS;

#[cfg(feature = "p2p")]
use wrfcoin_p2p::{P2pClient, P2pCommand};

/// Outcome of one [`BftFinalityRuntime::maybe_cast_vote`] poll tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoteCastOutcome {
    /// `bft_finality_v1` is not active at the current chain height.
    Inactive,
    /// Node has no producer signer, genesis/committee is not ready, or signer is
    /// not a member of the active committee.
    NotEligible,
    /// Current canonical tip is already finalized or already voted on.
    AlreadyVotedOrFinalized,
    /// Refused to vote because `META_BFT_LAST_VOTED` recorded a conflicting
    /// block hash or higher height (crash-restart anti-equivocation fence).
    RefusedEquivocationGuard {
        tip_height: u64,
        last_voted_height: u64,
    },
    /// Signed and emitted a fresh vote (and optional certificate if local
    /// submission crossed `> 2/3` quorum).
    Voted {
        vote: TaggedFinalityVote,
        certificate: Option<TaggedFinalityCertificate>,
    },
}

/// Outcome of handling an inbound `BFT_WIRE_VERSION_V2` vote payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundVoteOutcome {
    Inactive,
    DecodeFailed,
    Accepted {
        certificate: Option<TaggedFinalityCertificate>,
    },
    Rejected {
        equivocations: Vec<TaggedEquivocationEvidence>,
    },
}

/// Outcome of handling an inbound `BFT_WIRE_VERSION_V2` certificate payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundCertOutcome {
    Inactive,
    DecodeFailed,
    Rejected,
    Accepted {
        block_height: u64,
        participation_bps: u16,
    },
}

/// Minimum interval between re-broadcasts of the exact same signed vote while
/// the canonical tip remains above `finalized_height` (e.g., while a peer is
/// reconnecting or gossipsub mesh is warming up). Sized just above libp2p
/// gossipsub's 60-second duplicate-message cache so re-broadcasts are actually
/// forwarded instead of dropped as duplicates. Zero re-signing when cached and
/// strictly identical `(height, block_hash)` so it can never equivocate.
const VOTE_REBROADCAST_INTERVAL: std::time::Duration = std::time::Duration::from_secs(65);

/// Runtime wrapper around [`TaggedBftFinalityGadget`] shared between the
/// periodic vote-emitter task and the P2P event consumer.
pub struct BftFinalityRuntime {
    chain_id: String,
    network_id: String,
    genesis_hash_bytes: Option<[u8; 32]>,
    gadget: Option<TaggedBftFinalityGadget>,
    /// `producer_set_hash` of the producer-set change the gadget was built
    /// from. Keyed by the whole canonical set (epoch, effective height and
    /// members), not the epoch alone: two canonical histories (e.g. across a
    /// reorg, or a pending change replaced before it took effect) can carry
    /// the same epoch with different members.
    active_set_hash: Option<[u8; 32]>,
    last_voted: Option<(u64, [u8; 32])>,
    recovery_fenced: bool,
    last_signed_vote: Option<(TaggedFinalityVote, std::time::Instant)>,
    signer: Option<Arc<dyn BlockSigner>>,
    hybrid_signer: Option<Arc<HybridCompositeSigner>>,
    participation_bps: Arc<AtomicU64>,
    #[cfg(test)]
    feature_active_override: Option<bool>,
}

impl BftFinalityRuntime {
    pub fn new(
        chain_id: impl Into<String>,
        network_id: impl Into<String>,
        initial_genesis_hex: Option<&str>,
        last_voted: Option<(u64, [u8; 32])>,
        signer: Option<Arc<dyn BlockSigner>>,
        participation_bps: Arc<AtomicU64>,
    ) -> Self {
        Self {
            chain_id: chain_id.into(),
            network_id: network_id.into(),
            genesis_hash_bytes: initial_genesis_hex.and_then(parse_hash_hex),
            gadget: None,
            active_set_hash: None,
            last_voted,
            recovery_fenced: false,
            last_signed_vote: None,
            signer,
            hybrid_signer: None,
            participation_bps,
            #[cfg(test)]
            feature_active_override: None,
        }
    }

    /// A restored producer stays non-signing for this process lifetime.
    pub fn with_recovery_fence(mut self, fenced: bool) -> Self {
        self.recovery_fenced = fenced;
        self
    }

    /// Attach an optional hardware-sealed hybrid PQ composite signer
    /// (Stage 2E). When the active on-chain committee registers this node's
    /// hybrid [`TaggedPublicKey`], [`Self::maybe_cast_vote`] automatically
    /// emits `0x10`/`0x11` hybrid votes; during classical epochs it continues
    /// casting `0x01` Ed25519 votes for zero-downtime pre-staging.
    pub fn with_hybrid_signer(
        mut self,
        hybrid_signer: Option<Arc<HybridCompositeSigner>>,
    ) -> Self {
        self.hybrid_signer = hybrid_signer;
        self
    }

    #[cfg(test)]
    pub fn with_feature_active_override(mut self, active: bool) -> Self {
        self.feature_active_override = Some(active);
        self
    }

    fn is_feature_active(&self, height: u64) -> bool {
        #[cfg(test)]
        if let Some(override_val) = self.feature_active_override {
            return override_val;
        }
        feature_active(ConsensusFeature::BftFinalityV1, height)
    }

    fn resolve_genesis_bytes(
        &mut self,
        chain: &Blockchain,
        genesis_hex: Option<&str>,
    ) -> Option<[u8; 32]> {
        if let Some(bytes) = self.genesis_hash_bytes {
            return Some(bytes);
        }
        if let Some(hex_str) = genesis_hex {
            if let Some(bytes) = parse_hash_hex(hex_str) {
                self.genesis_hash_bytes = Some(bytes);
                return Some(bytes);
            }
        }
        if let Some(block1) = chain.block_at_height(1) {
            let bytes: [u8; 32] = block1.hash.unwrap_or_else(|| block1.calculate_hash()).into();
            self.genesis_hash_bytes = Some(bytes);
            return Some(bytes);
        }
        None
    }

    /// The producer-set change in force at `height` in `chain`'s canonical
    /// history (the greatest `effective_height <= height`).
    fn set_in_force_at(
        chain: &Blockchain,
        height: u64,
    ) -> Option<&wrfcoin_shared_protocol::consensus::producer_set::ProducerSetChange> {
        chain
            .state
            .producer_set_history
            .iter()
            .rev()
            .find(|entry| entry.effective_height <= height)
    }

    /// Ensure `self.gadget` tracks the active on-chain `ProducerSetChange` at
    /// `chain.height` and advance its future-vote window reference height.
    ///
    /// Returns `false` if `bft_finality_v1` is inactive at `chain.height`, if
    /// genesis is not yet resolved, or if no producer set covers `chain.height`.
    fn sync_committee(
        &mut self,
        chain: &Blockchain,
        genesis_hex: Option<&str>,
        finality_signal_tx: Option<&FinalitySignalSender>,
    ) -> bool {
        if !self.is_feature_active(chain.height) {
            return false;
        }
        let Some(genesis_bytes) = self.resolve_genesis_bytes(chain, genesis_hex) else {
            return false;
        };
        let Some(producer_set) = Self::set_in_force_at(chain, chain.height) else {
            return false;
        };
        let set_hash: [u8; 32] = producer_set.producer_set_hash().into();

        let needs_rebuild = self.gadget.is_none() || self.active_set_hash != Some(set_hash);
        if needs_rebuild {
            let scope = TaggedFinalityScope::new(
                self.chain_id.clone(),
                self.network_id.clone(),
                genesis_bytes,
            );
            match TaggedBftFinalityGadget::from_producer_set(
                scope,
                producer_set,
                finality_signal_tx.cloned(),
            ) {
                Ok(mut gadget) => {
                    gadget.set_reference_height(chain.height);
                    log::info!(
                        "Tagged BFT finality committee synced: epoch={} validators={} required_weight={}/{}",
                        gadget.epoch(),
                        gadget.validator_count(),
                        gadget.required_weight(),
                        gadget.total_weight()
                    );
                    self.active_set_hash = Some(set_hash);
                    self.gadget = Some(gadget);
                },
                Err(err) => {
                    log::warn!(
                        "Failed to build tagged BFT finality committee for epoch {}: {err}",
                        producer_set.epoch
                    );
                    return false;
                },
            }
        } else if let Some(gadget) = self.gadget.as_mut() {
            gadget.set_reference_height(chain.height);
        }

        // If a quorum certificate arrived slightly before we applied its block,
        // re-emit the finality signal now that the canonical block is present.
        if let (Some(gadget), Some(tx)) = (self.gadget.as_ref(), finality_signal_tx) {
            if let Some(cert) = gadget.last_certificate() {
                if cert.block_height > chain.finalized_height() {
                    if let Some(block) = chain.block_at_height(cert.block_height) {
                        let local_hash: [u8; 32] =
                            block.hash.unwrap_or_else(|| block.calculate_hash()).into();
                        if local_hash == cert.block_hash {
                            emit_finality_signal(
                                tx,
                                FinalitySignal::new(
                                    cert.block_height,
                                    cert.block_hash,
                                    "bft-gadget-v2",
                                ),
                            );
                        }
                    }
                }
            }
        }

        true
    }

    fn record_participation_bps(&self, bps: u16) {
        self.participation_bps
            .store(u64::from(bps), Ordering::Relaxed);
        // determinism-ok: Prometheus telemetry gauge; never enters consensus state, blocks, or signatures.
        CORE_METRICS.validator_participation_rate.set(f64::from(bps) / 10_000.0);
    }

    /// Evaluate the canonical tip and, if eligible, durably persist
    /// `META_BFT_LAST_VOTED` **before** signing and broadcasting a v2 vote.
    pub async fn maybe_cast_vote(
        &mut self,
        blockchain: &Arc<RwLock<Blockchain>>,
        storage: &Arc<RwLock<Storage>>,
        genesis_hex: Option<&str>,
        finality_signal_tx: Option<&FinalitySignalSender>,
    ) -> VoteCastOutcome {
        if self.recovery_fenced {
            return VoteCastOutcome::RefusedEquivocationGuard {
                tip_height: blockchain.read().await.height,
                last_voted_height: self.last_voted.map_or(0, |(height, _)| height),
            };
        }
        if self.signer.is_none() && self.hybrid_signer.is_none() {
            return VoteCastOutcome::NotEligible;
        }
        let classical_signer = self.signer.clone();
        let hybrid_signer = self.hybrid_signer.clone();

        enum SelectedVoteSigner {
            Hybrid(Arc<HybridCompositeSigner>),
            Classical(Arc<dyn BlockSigner>),
        }

        let (tip_height, tip_hash, epoch, validator_set_hash, voter_key_id, digest, selected_signer) =
        {
            let chain = blockchain.read().await;
            if !self.is_feature_active(chain.height) {
                return VoteCastOutcome::Inactive;
            }
            if !self.sync_committee(&chain, genesis_hex, finality_signal_tx) {
                return VoteCastOutcome::NotEligible;
            }
            let tip_height = chain.height;
            if tip_height == 0 || tip_height <= chain.finalized_height() {
                return VoteCastOutcome::AlreadyVotedOrFinalized;
            }
            let tip_hash: [u8; 32] = chain.tip.into();

            if let Some((prev_h, prev_hash)) = self.last_voted {
                if tip_height < prev_h {
                    log::warn!(
                        "BFT voter refusing to regress height: tip={tip_height} < last_voted={prev_h}"
                    );
                    return VoteCastOutcome::RefusedEquivocationGuard {
                        tip_height,
                        last_voted_height: prev_h,
                    };
                }
                if tip_height == prev_h {
                    if prev_hash == tip_hash {
                        // Same canonical block is still unfinalized (`tip_height > finalized_height`).
                        // Re-broadcasting the identical cached signed vote every
                        // `VOTE_REBROADCAST_INTERVAL` heals gossipsub mesh warm-up
                        // and peer reconnect races without re-signing or equivocating.
                        if let Some((cached_vote, last_sent)) = self.last_signed_vote.as_mut() {
                            if cached_vote.block_height == tip_height
                                && cached_vote.block_hash == tip_hash
                            {
                                // determinism-ok: node-local vote rebroadcast throttle; never enters consensus state or blocks.
                                if last_sent.elapsed() >= VOTE_REBROADCAST_INTERVAL {
                                    // determinism-ok: node-local vote rebroadcast throttle; never enters consensus state or blocks.
                                    *last_sent = std::time::Instant::now();
                                    return VoteCastOutcome::Voted {
                                        vote: cached_vote.clone(),
                                        certificate: None,
                                    };
                                }
                                return VoteCastOutcome::AlreadyVotedOrFinalized;
                            }
                        }
                        // Restarted after persisting `META_BFT_LAST_VOTED` for this
                        // exact `(tip_height, tip_hash)` while still unfinalized:
                        // fall through to deterministically re-sign the identical
                        // block so all-node restarts recover cleanly.
                    } else {
                        log::error!(
                            "BFT voter refusing same-height conflicting vote at height {tip_height} \
                             (already voted for {}, tip is {})",
                            hex::encode(prev_hash),
                            hex::encode(tip_hash)
                        );
                        return VoteCastOutcome::RefusedEquivocationGuard {
                            tip_height,
                            last_voted_height: prev_h,
                        };
                    }
                }
            }

            let Some(gadget) = self.gadget.as_ref() else {
                return VoteCastOutcome::NotEligible;
            };

            // Stage 2E: prefer the hardware-sealed hybrid composite signer when
            // the active on-chain committee contains this validator's hybrid
            // TaggedPublicKey; otherwise fall back to classical Ed25519 so
            // operators can pre-stage sealed PQ envelopes before rotation.
            let (suite, voter_key_id, selected_signer) = if let Some(hybrid) =
                hybrid_signer.as_ref().filter(|h| {
                    gadget
                        .validator_by_key_id(&h.tagged_public_key().key_id())
                        .is_some()
                }) {
                (
                    hybrid.suite(),
                    hybrid.tagged_public_key().key_id(),
                    SelectedVoteSigner::Hybrid(Arc::clone(hybrid)),
                )
            } else if let Some(signer) = classical_signer {
                let voter_pk = TaggedPublicKey::from_ed25519(&signer.public_key());
                let voter_key_id = voter_pk.key_id();
                if gadget.validator_by_key_id(&voter_key_id).is_none() {
                    return VoteCastOutcome::NotEligible;
                }
                (
                    CryptoSuiteId::Ed25519,
                    voter_key_id,
                    SelectedVoteSigner::Classical(signer),
                )
            } else {
                return VoteCastOutcome::NotEligible;
            };

            let digest = gadget.signing_digest_for(suite, tip_hash, tip_height, voter_key_id);
            (
                tip_height,
                tip_hash,
                gadget.epoch(),
                gadget.validator_set_hash(),
                voter_key_id,
                digest,
                selected_signer,
            )
        };

        // CRITICAL SAFETY ORDER: durably commit `META_BFT_LAST_VOTED` BEFORE
        // calling the signer or broadcasting on P2P, so a crash/restart can
        // never sign a conflicting block at `tip_height`.
        {
            let st = storage.read().await;
            if let Err(err) = st.persist_bft_last_voted(tip_height, tip_hash).await {
                log::error!(
                    "BFT voter refused to sign at height {tip_height}: failed to persist META_BFT_LAST_VOTED: {err}"
                );
                return VoteCastOutcome::RefusedEquivocationGuard {
                    tip_height,
                    last_voted_height: self.last_voted.map(|(h, _)| h).unwrap_or(0),
                };
            }
        }
        self.last_voted = Some((tip_height, tip_hash));

        // Sign on the blocking pool so PKCS#11 / YubiKey / remote-signer / ML-DSA
        // signing never stalls the Tokio runtime.
        let sig_res = tokio::task::spawn_blocking(move || match selected_signer {
            SelectedVoteSigner::Hybrid(hybrid) => hybrid.sign_tagged(&digest),
            SelectedVoteSigner::Classical(signer) => {
                signer.sign(&digest).map(|sig| TaggedSignature::from_ed25519(&sig))
            },
        })
        .await;
        let signature = match sig_res {
            Ok(Ok(sig)) => sig,
            Ok(Err(err)) => {
                log::error!("BFT voter signing failed at height {tip_height}: {err:#}");
                return VoteCastOutcome::NotEligible;
            },
            Err(err) => {
                log::error!("BFT voter signing task failed at height {tip_height}: {err}");
                return VoteCastOutcome::NotEligible;
            },
        };

        let vote = TaggedFinalityVote {
            version: BFT_WIRE_VERSION_V2,
            block_hash: tip_hash,
            block_height: tip_height,
            epoch,
            validator_set_hash,
            voter_key_id,
            signature,
        };

        let mut certificate = None;
        if let Some(gadget) = self.gadget.as_mut() {
            match gadget.submit_vote_verified(vote.clone()) {
                Ok(event) => {
                    if !matches!(event, FinalityEvent::DuplicateVoteRejected { .. }) {
                        CORE_METRICS.bft_finality_votes_received_total.inc();
                    }
                    if matches!(event, FinalityEvent::BlockFinalized { .. }) {
                        CORE_METRICS.bft_finality_certificates_emitted_total.inc();
                        let bps = gadget.participation_bps();
                        certificate = gadget.last_certificate().cloned();
                        self.record_participation_bps(bps);
                    }
                },
                Err(err) => {
                    log::warn!(
                        "Locally constructed BFT vote at height {tip_height} was not accepted by gadget: {err}"
                    );
                },
            }
        }

        // determinism-ok: node-local vote rebroadcast throttle; never enters consensus state or blocks.
        self.last_signed_vote = Some((vote.clone(), std::time::Instant::now()));

        VoteCastOutcome::Voted { vote, certificate }
    }

    /// Process an inbound `BFT_WIRE_VERSION_V2` vote payload from a peer.
    pub async fn handle_inbound_vote(
        &mut self,
        peer_label: &str,
        vote_bytes: &[u8],
        blockchain: &Arc<RwLock<Blockchain>>,
        genesis_hex: Option<&str>,
        finality_signal_tx: Option<&FinalitySignalSender>,
    ) -> InboundVoteOutcome {
        {
            let chain = blockchain.read().await;
            if !self.sync_committee(&chain, genesis_hex, finality_signal_tx) {
                return InboundVoteOutcome::Inactive;
            }
        }

        let vote = match TaggedFinalityVote::from_wire(vote_bytes) {
            Ok(v) => v,
            Err(err) => {
                log::debug!("Malformed v2 FinalityVote from {peer_label}: {err}");
                return InboundVoteOutcome::DecodeFailed;
            },
        };

        // The vote must be for a height whose committee is the one the gadget
        // holds. A vote for a height under another producer set (delayed
        // across a set change, or from a peer on another history) is not
        // counted against this committee.
        {
            let chain = blockchain.read().await;
            let vote_set_hash: Option<[u8; 32]> =
                Self::set_in_force_at(&chain, vote.block_height).map(|set| set.producer_set_hash().into());
            if vote_set_hash.is_none() || vote_set_hash != self.active_set_hash {
                log::debug!(
                    "v2 FinalityVote from {peer_label} at height {} is for another committee; not counted",
                    vote.block_height
                );
                return InboundVoteOutcome::Rejected { equivocations: Vec::new() };
            }
        }

        let Some(gadget) = self.gadget.as_mut() else {
            return InboundVoteOutcome::Inactive;
        };

        match gadget.submit_vote_verified(vote) {
            Ok(event) => {
                if !matches!(event, FinalityEvent::DuplicateVoteRejected { .. }) {
                    CORE_METRICS.bft_finality_votes_received_total.inc();
                }
                let mut certificate = None;
                if matches!(event, FinalityEvent::BlockFinalized { .. }) {
                    CORE_METRICS.bft_finality_certificates_emitted_total.inc();
                    let bps = gadget.participation_bps();
                    certificate = gadget.last_certificate().cloned();
                    self.record_participation_bps(bps);
                }
                InboundVoteOutcome::Accepted { certificate }
            },
            Err(err) => {
                let equivocations = gadget.take_equivocations();
                for proof in &equivocations {
                    CORE_METRICS.inc_malicious_validator_detected();
                    log::error!(
                        "BFT EQUIVOCATION DETECTED: validator={} key_id={} height={} hash_a={} hash_b={} via={peer_label}",
                        proof.validator_id,
                        proof.voter_key_id.to_hex(),
                        proof.block_height,
                        hex::encode(proof.first_vote.block_hash),
                        hex::encode(proof.second_vote.block_hash),
                    );
                }
                if matches!(err, TaggedBftError::Equivocation { .. }) && equivocations.is_empty() {
                    CORE_METRICS.inc_malicious_validator_detected();
                }
                log::debug!("v2 FinalityVote from {peer_label} rejected: {err}");
                InboundVoteOutcome::Rejected { equivocations }
            },
        }
    }

    /// Process an inbound `BFT_WIRE_VERSION_V2` certificate payload from a peer.
    pub async fn handle_inbound_cert(
        &mut self,
        peer_label: &str,
        cert_bytes: &[u8],
        blockchain: &Arc<RwLock<Blockchain>>,
        genesis_hex: Option<&str>,
        finality_signal_tx: Option<&FinalitySignalSender>,
    ) -> InboundCertOutcome {
        let (cert, cert_committee) = {
            let chain = blockchain.read().await;
            if !self.sync_committee(&chain, genesis_hex, finality_signal_tx) {
                return InboundCertOutcome::Inactive;
            }
            let cert = match TaggedFinalityCertificate::from_wire(cert_bytes) {
                Ok(c) => c,
                Err(err) => {
                    log::debug!("Malformed v2 FinalityCertificate from {peer_label}: {err}");
                    return InboundCertOutcome::DecodeFailed;
                },
            };
            if cert.block_height <= chain.finalized_height() {
                log::debug!(
                    "v2 FinalityCertificate from {peer_label} ignored: height {} <= finalized {}",
                    cert.block_height,
                    chain.finalized_height()
                );
                return InboundCertOutcome::Rejected;
            }
            let Some(block) = chain.block_at_height(cert.block_height) else {
                log::warn!(
                    "v2 FinalityCertificate from {peer_label} rejected: unknown local block at height {}",
                    cert.block_height
                );
                return InboundCertOutcome::Rejected;
            };
            let local_hash: [u8; 32] = block.hash.unwrap_or_else(|| block.calculate_hash()).into();
            if local_hash != cert.block_hash {
                log::warn!(
                    "v2 FinalityCertificate from {peer_label} rejected: hash mismatch at height {}",
                    cert.block_height
                );
                return InboundCertOutcome::Rejected;
            }
            // Validate against the committee in force at the certificate's
            // own height. When that is not the tip's committee (a delayed
            // certificate across a producer-set change), build it from the
            // canonical history for this check only.
            let Some(set) = Self::set_in_force_at(&chain, cert.block_height) else {
                return InboundCertOutcome::Rejected;
            };
            let set_hash: [u8; 32] = set.producer_set_hash().into();
            let committee = if Some(set_hash) == self.active_set_hash {
                None
            } else {
                let Some(genesis_bytes) = self.genesis_hash_bytes else {
                    return InboundCertOutcome::Rejected;
                };
                let scope = TaggedFinalityScope::new(self.chain_id.clone(), self.network_id.clone(), genesis_bytes);
                match TaggedBftFinalityGadget::from_producer_set(scope, set, None) {
                    Ok(gadget) => Some(gadget),
                    Err(err) => {
                        log::warn!(
                            "v2 FinalityCertificate from {peer_label} rejected: no committee for height {}: {err}",
                            cert.block_height
                        );
                        return InboundCertOutcome::Rejected;
                    },
                }
            };
            (cert, committee)
        };

        let Some(active) = self.gadget.as_ref() else {
            return InboundCertOutcome::Inactive;
        };
        let gadget = cert_committee.as_ref().unwrap_or(active);
        if let Err(err) = gadget.validate_certificate(&cert) {
            log::warn!("v2 FinalityCertificate from {peer_label} failed BFT validation: {err}");
            return InboundCertOutcome::Rejected;
        }

        let bps = certificate_participation_bps(&cert, gadget.validator_count());
        self.record_participation_bps(bps);

        log::info!(
            "v2 FinalityCertificate from {peer_label} accepted: height={} votes={}/{} weight={}/{}",
            cert.block_height,
            cert.votes.len(),
            gadget.validator_count(),
            cert.total_vote_weight,
            cert.total_validator_weight
        );

        if let Some(tx) = finality_signal_tx {
            emit_finality_signal(
                tx,
                FinalitySignal::new(cert.block_height, cert.block_hash, "bft-cert-gossip-v2"),
            );
            CORE_METRICS.bft_finality_certificates_emitted_total.inc();
        }

        InboundCertOutcome::Accepted {
            block_height: cert.block_height,
            participation_bps: bps,
        }
    }

    /// Expose last persisted `(height, block_hash)` voted on (for diagnostics/tests).
    #[cfg(test)]
    pub fn last_voted(&self) -> Option<(u64, [u8; 32])> {
        self.last_voted
    }
}

/// Returns `true` when raw P2P finality bytes carry the `BFT_WIRE_VERSION_V2`
/// (`0x02`) discriminator prefix.
pub fn is_tagged_v2_wire_payload(bytes: &[u8]) -> bool {
    bytes.first().copied() == Some(BFT_WIRE_VERSION_V2)
}

/// Broadcast a v2 [`TaggedFinalityVote`] over P2P gossipsub.
#[cfg(feature = "p2p")]
pub fn broadcast_tagged_vote(p2p: &Option<P2pClient>, vote: &TaggedFinalityVote) {
    let Some(client) = p2p.as_ref() else {
        return;
    };
    let bytes = match vote.to_wire() {
        Ok(b) => b,
        Err(err) => {
            log::warn!("Failed to encode v2 TaggedFinalityVote for broadcast: {err}");
            return;
        },
    };
    if let Err(err) = client
        .command_tx
        .try_send(P2pCommand::BroadcastFinalityVote { vote_bytes: bytes })
    {
        log::warn!("Failed to enqueue v2 TaggedFinalityVote broadcast: {err}");
    }
}

/// Broadcast a v2 [`TaggedFinalityCertificate`] over P2P gossipsub.
#[cfg(feature = "p2p")]
pub fn broadcast_tagged_certificate(p2p: &Option<P2pClient>, cert: &TaggedFinalityCertificate) {
    let Some(client) = p2p.as_ref() else {
        return;
    };
    let bytes = match cert.to_wire() {
        Ok(b) => b,
        Err(err) => {
            log::warn!("Failed to encode v2 TaggedFinalityCertificate for broadcast: {err}");
            return;
        },
    };
    if let Err(err) = client
        .command_tx
        .try_send(P2pCommand::BroadcastFinalityCertificate { cert_bytes: bytes })
    {
        log::warn!("Failed to enqueue v2 TaggedFinalityCertificate broadcast: {err}");
    }
}

fn parse_hash_hex(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim().strip_prefix("0x").unwrap_or(raw.trim());
    let decoded = hex::decode(trimmed).ok()?;
    decoded.try_into().ok()
}

fn certificate_participation_bps(cert: &TaggedFinalityCertificate, committee_size: usize) -> u16 {
    let total = committee_size as u64;
    if total == 0 {
        return 0;
    }
    let num = (cert.votes.len() as u64).saturating_mul(10_000);
    (num / total).min(10_000) as u16
}

/// Serializes tests that read exact deltas on the process-global
/// `CORE_METRICS.bft_finality_votes_received_total` counter across `.await`.
#[cfg(test)]
pub(crate) static BFT_VOTE_COUNTER_GUARD: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use wrfcoin_native_chain::blockchain::block::Block;
    use wrfcoin_shared_protocol::consensus::producer_set::{ProducerMember, ProducerSetChange};
    use wrfcoin_shared_protocol::crypto::hash::Hash;
    use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey, Signature};
    use wrfcoin_shared_protocol::crypto::signer::SignerProvenance;

    struct TestSigner {
        sk: PrivateKey,
        pk: PublicKey,
        provenance: SignerProvenance,
    }

    impl std::fmt::Debug for TestSigner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("TestSigner")
                .field("pk", &self.pk.to_hex())
                .finish()
        }
    }

    impl BlockSigner for TestSigner {
        fn sign(&self, payload: &[u8]) -> anyhow::Result<Signature> {
            Ok(self.sk.sign(payload))
        }
        fn public_key(&self) -> PublicKey {
            self.pk.clone()
        }
        fn provenance(&self) -> &SignerProvenance {
            &self.provenance
        }
    }

    fn test_signer(seed: u8) -> Arc<dyn BlockSigner> {
        let sk = PrivateKey::from_bytes(&[seed; 32]).expect("valid 32-byte seed");
        let pk = PublicKey::from_private_key(&sk);
        Arc::new(TestSigner {
            sk,
            pk,
            provenance: SignerProvenance::EnvKey {
                var_name: "TEST_BFT_SIGNER".to_string(),
            },
        })
    }

    fn make_chain_with_blocks(count: u64) -> Blockchain {
        let mut chain = Blockchain::default();
        let mut prev = Hash::default();
        for height in 1..=count {
            let mut block = Block::new(1, prev, Vec::new(), 1, height);
            let hash = block.calculate_hash();
            block.set_hash(hash);
            prev = hash;
            chain.add_block(block).expect("block applies");
        }
        chain
    }

    fn attach_three_producers(chain: &mut Blockchain, signers: &[Arc<dyn BlockSigner>; 3]) {
        let members = signers
            .iter()
            .enumerate()
            .map(|(i, s)| ProducerMember {
                producer_id: format!("producer-{}", i + 1),
                public_key: s
                    .public_key()
                    .as_bytes()
                    .try_into()
                    .expect("ed25519 pubkey is 32 bytes"),
                payout_address: String::new(),
            })
            .collect();
        chain
            .state
            .producer_set_history
            .push(ProducerSetChange::new(1, 1, members));
    }

    fn temp_storage() -> (Arc<RwLock<Storage>>, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "wrfcoin_bft_runtime_test_{}.redb",
            uuid::Uuid::new_v4()
        ));
        let storage = Storage::open(&path, 100).expect("open temp storage");
        (Arc::new(RwLock::new(storage)), path)
    }

    fn producer_set_of(signers: &[&Arc<dyn BlockSigner>], epoch: u64, effective: u64) -> ProducerSetChange {
        let members = signers
            .iter()
            .enumerate()
            .map(|(i, s)| ProducerMember {
                producer_id: format!("producer-{}", i + 1),
                public_key: s.public_key().as_bytes().try_into().expect("ed25519 pubkey is 32 bytes"),
                payout_address: String::new(),
            })
            .collect();
        ProducerSetChange::new(epoch, effective, members)
    }

    /// A classical vote at (`height`, `hash`) by `signer` for `committee`.
    fn vote_for(
        committee: &TaggedBftFinalityGadget,
        signer: &Arc<dyn BlockSigner>,
        height: u64,
        hash: [u8; 32],
    ) -> TaggedFinalityVote {
        let voter_key_id = TaggedPublicKey::from_ed25519(&signer.public_key()).key_id();
        let digest = committee.signing_digest_for(CryptoSuiteId::Ed25519, hash, height, voter_key_id);
        TaggedFinalityVote {
            version: BFT_WIRE_VERSION_V2,
            block_hash: hash,
            block_height: height,
            epoch: committee.epoch(),
            validator_set_hash: committee.validator_set_hash(),
            voter_key_id,
            signature: TaggedSignature::from_ed25519(&signer.sign(&digest).unwrap()),
        }
    }

    /// A replaced pending change can keep the epoch number with other
    /// members (or a reorg can move to such a history): the committee must
    /// follow the in-force SET, not the epoch number.
    #[tokio::test]
    async fn committee_follows_the_in_force_set_not_the_epoch_number() {
        let a = [test_signer(61), test_signer(62), test_signer(63)];
        let b4 = test_signer(64);
        let mut chain = make_chain_with_blocks(5);
        chain.state.producer_set_history.push(producer_set_of(&[&a[0], &a[1], &a[2]], 1, 1));
        let mut rt = BftFinalityRuntime::new("888", "testnet", None, None, None, Arc::new(AtomicU64::new(0)))
            .with_feature_active_override(true);
        assert!(rt.sync_committee(&chain, None, None));
        let first = rt.gadget.as_ref().unwrap().validator_set_hash();

        // Same epoch (1) and effective height, different members.
        chain.state.producer_set_history = vec![producer_set_of(&[&a[0], &a[1], &b4], 1, 1)];
        assert!(rt.sync_committee(&chain, None, None));
        let second = rt.gadget.as_ref().unwrap().validator_set_hash();
        assert_ne!(first, second, "the committee was rebuilt for the new members");
        let expected = TaggedBftFinalityGadget::from_producer_set(
            TaggedFinalityScope::new("888".to_string(), "testnet".to_string(), rt.genesis_hash_bytes.unwrap()),
            &chain.state.producer_set_history[0],
            None,
        )
        .unwrap()
        .validator_set_hash();
        assert_eq!(second, expected);
    }

    /// Across the first block of a new producer set: a delayed vote for a
    /// height under the old set is not counted against the new committee, and
    /// a certificate for such a height is validated against the committee that
    /// was in force at that height.
    #[tokio::test]
    async fn delayed_votes_and_certificates_across_a_set_change_use_their_own_height_committee() {
        let _vote_guard = super::BFT_VOTE_COUNTER_GUARD.lock().await;
        let a = [test_signer(71), test_signer(72), test_signer(73)];
        let b3 = test_signer(74);
        // Set A from height 1, set B (a0, a1, b3) from height 6; tip 7 is under B.
        let mut base = make_chain_with_blocks(7);
        base.state.producer_set_history.push(producer_set_of(&[&a[0], &a[1], &a[2]], 1, 1));
        base.state.producer_set_history.push(producer_set_of(&[&a[0], &a[1], &b3], 2, 6));
        let hash5: [u8; 32] = base.block_at_height(5).unwrap().hash.unwrap().into();
        let genesis: [u8; 32] = base.block_at_height(1).unwrap().hash.unwrap().into();
        let scope = TaggedFinalityScope::new("888".to_string(), "testnet".to_string(), genesis);
        let set_a = base.state.producer_set_history[0].clone();
        let chain = Arc::new(RwLock::new(base));

        // Committee A finalizes height 5 (built directly from set A).
        let mut committee_a = TaggedBftFinalityGadget::from_producer_set(scope.clone(), &set_a, None).unwrap();
        committee_a.set_reference_height(5);
        let old_votes: Vec<_> = a.iter().map(|s| vote_for(&committee_a, s, 5, hash5)).collect();
        for v in &old_votes {
            let _ = committee_a.submit_vote_verified(v.clone()).unwrap();
        }
        let cert5 = committee_a.last_certificate().cloned().expect("3/3 of set A finalize height 5");

        let (tx, mut rx) = wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let mut rt = BftFinalityRuntime::new("888", "testnet", None, None, None, Arc::new(AtomicU64::new(0)))
            .with_feature_active_override(true);

        // A delayed set-A vote for height 5 is not counted against set B.
        let out = rt.handle_inbound_vote("peer-a", &old_votes[2].to_wire().unwrap(), &chain, None, Some(&tx)).await;
        assert_eq!(out, InboundVoteOutcome::Rejected { equivocations: Vec::new() });

        // A vote for height 5 bound to the current committee (set B) by a
        // member of both sets is not counted either: height 5's committee is
        // set A, whatever committee the vote names.
        let committee_b = rt.gadget.as_ref().expect("committee B synced");
        let rebound = vote_for(committee_b, &a[0], 5, hash5);
        let out = rt.handle_inbound_vote("peer-a", &rebound.to_wire().unwrap(), &chain, None, Some(&tx)).await;
        assert_eq!(out, InboundVoteOutcome::Rejected { equivocations: Vec::new() });

        // The set-A certificate for height 5 is accepted: it is checked against set A.
        let out = rt.handle_inbound_cert("peer-a", &cert5.to_wire().unwrap(), &chain, None, Some(&tx)).await;
        assert_eq!(out, InboundCertOutcome::Accepted { block_height: 5, participation_bps: 10_000 });
        assert_eq!(rx.try_recv().expect("finality signal for height 5").height, 5);

        // A set-B vote for the tip is counted.
        let hash7: [u8; 32] = chain.read().await.tip.into();
        let committee_b = rt.gadget.as_ref().unwrap();
        let v = vote_for(committee_b, &b3, 7, hash7);
        let out = rt.handle_inbound_vote("peer-b", &v.to_wire().unwrap(), &chain, None, Some(&tx)).await;
        assert_eq!(out, InboundVoteOutcome::Accepted { certificate: None });
    }

    #[tokio::test]
    async fn bft_high_water_catch_up_cannot_enable_voting_in_process() {
        let (storage, path) = temp_storage();
        let mut runtime = BftFinalityRuntime::new(
            "888", "testnet", None, Some((15, [0x11; 32])), None, Arc::new(AtomicU64::new(0)),
        ).with_recovery_fence(true);
        for tip_height in [10, 15, 16] {
            let chain = Arc::new(RwLock::new(make_chain_with_blocks(tip_height)));
            assert_eq!(
                runtime.maybe_cast_vote(&chain, &storage, None, None).await,
                VoteCastOutcome::RefusedEquivocationGuard { tip_height, last_voted_height: 15 }
            );
        }
        assert_eq!(storage.read().await.load_bft_last_voted().unwrap(), None);
        drop(storage);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn inactive_feature_is_strict_noop() {
        let signers = [test_signer(1), test_signer(2), test_signer(3)];
        let mut chain = make_chain_with_blocks(5);
        attach_three_producers(&mut chain, &signers);
        let chain = Arc::new(RwLock::new(chain));
        let (storage, path) = temp_storage();
        let (tx, mut rx) =
            wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let bps = Arc::new(AtomicU64::new(0));

        // Default unscheduled `bft_finality_v1` must cast zero votes and write nothing.
        let mut rt = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            Some(signers[0].clone()),
            bps.clone(),
        )
        .with_feature_active_override(false);

        let outcome = rt
            .maybe_cast_vote(&chain, &storage, None, Some(&tx))
            .await;
        assert_eq!(outcome, VoteCastOutcome::Inactive);
        assert_eq!(storage.read().await.load_bft_last_voted().unwrap(), None);
        assert_eq!(bps.load(Ordering::Relaxed), 0);
        assert!(rx.try_recv().is_err());

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn three_producer_runtime_votes_finalizes_gossips_cert_and_blocks_restart_equivocation() {
        let _vote_guard = super::BFT_VOTE_COUNTER_GUARD.lock().await;
        let signers = [test_signer(11), test_signer(22), test_signer(33)];
        let mut base_chain = make_chain_with_blocks(5);
        attach_three_producers(&mut base_chain, &signers);
        let tip_hash: [u8; 32] = base_chain.tip.into();
        let chain = Arc::new(RwLock::new(base_chain.clone()));

        let (st1, p1) = temp_storage();
        let (st2, p2) = temp_storage();
        let (st3, p3) = temp_storage();
        let (tx1, mut rx1) =
            wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let (tx4, mut rx4) =
            wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let bps1 = Arc::new(AtomicU64::new(0));
        let bps4 = Arc::new(AtomicU64::new(0));

        let mut rt1 = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            Some(signers[0].clone()),
            bps1.clone(),
        )
        .with_feature_active_override(true);
        let mut rt2 = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            Some(signers[1].clone()),
            Arc::new(AtomicU64::new(0)),
        )
        .with_feature_active_override(true);
        let mut rt3 = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            Some(signers[2].clone()),
            Arc::new(AtomicU64::new(0)),
        )
        .with_feature_active_override(true);
        // Follower/observer node (no producer signer) receiving the certificate.
        let mut rt4 = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            None,
            bps4.clone(),
        )
        .with_feature_active_override(true);

        // Each producer votes on height 5.
        let VoteCastOutcome::Voted {
            vote: v1,
            certificate: c1,
        } = rt1
            .maybe_cast_vote(&chain, &st1, None, Some(&tx1))
            .await
        else {
            panic!("producer 1 must cast a vote at height 5");
        };
        assert!(c1.is_none(), "1/3 votes must not finalize");
        assert_eq!(st1.read().await.load_bft_last_voted().unwrap(), Some((5, tip_hash)));
        assert_eq!(rt1.last_voted(), Some((5, tip_hash)));
        // Polling again at the same tip is a no-op (no duplicate signing).
        assert_eq!(
            rt1.maybe_cast_vote(&chain, &st1, None, Some(&tx1)).await,
            VoteCastOutcome::AlreadyVotedOrFinalized
        );

        let VoteCastOutcome::Voted { vote: v2, .. } = rt2
            .maybe_cast_vote(&chain, &st2, None, None)
            .await
        else {
            panic!("producer 2 must cast a vote at height 5");
        };
        let VoteCastOutcome::Voted { vote: v3, .. } = rt3
            .maybe_cast_vote(&chain, &st3, None, None)
            .await
        else {
            panic!("producer 3 must cast a vote at height 5");
        };

        // Feed v2 and v3 into rt1 over wire framing -> 3/3 finalizes height 5!
        let out2 = rt1
            .handle_inbound_vote("peer-2", &v2.to_wire().unwrap(), &chain, None, Some(&tx1))
            .await;
        assert_eq!(out2, InboundVoteOutcome::Accepted { certificate: None });
        assert!(rx1.try_recv().is_err(), "2/3 must NOT finalize on 3-node committee");

        let out3 = rt1
            .handle_inbound_vote("peer-3", &v3.to_wire().unwrap(), &chain, None, Some(&tx1))
            .await;
        let InboundVoteOutcome::Accepted {
            certificate: Some(cert),
        } = out3
        else {
            panic!("3/3 votes must produce a TaggedFinalityCertificate");
        };
        assert_eq!(cert.block_height, 5);
        assert_eq!(cert.votes.len(), 3);
        assert_eq!(bps1.load(Ordering::Relaxed), 10_000);
        let sig1 = rx1.try_recv().expect("rt1 must emit FinalitySignal");
        assert_eq!(sig1.height, 5);
        assert_eq!(sig1.block_hash, tip_hash);

        // Follower rt4 accepts the v2 wire certificate and advances finality.
        let cert_out = rt4
            .handle_inbound_cert("peer-1", &cert.to_wire().unwrap(), &chain, None, Some(&tx4))
            .await;
        assert_eq!(
            cert_out,
            InboundCertOutcome::Accepted {
                block_height: 5,
                participation_bps: 10_000,
            }
        );
        assert_eq!(bps4.load(Ordering::Relaxed), 10_000);
        let sig4 = rx4.try_recv().expect("rt4 must emit FinalitySignal from cert");
        assert_eq!(sig4.height, 5);
        assert_eq!(sig4.block_hash, tip_hash);
        let _ = v1;

        // Crash-restart simulation for producer 1: reopen storage, see a
        // conflicting fork at height 5 -> MUST refuse to vote (no self-equivocation).
        let persisted = st1.read().await.load_bft_last_voted().unwrap();
        let mut fork_chain = make_chain_with_blocks(4);
        attach_three_producers(&mut fork_chain, &signers);
        let mut fork_blk5 = Block::new(1, fork_chain.tip, Vec::new(), 99, 5);
        let fork_hash = fork_blk5.calculate_hash();
        fork_blk5.set_hash(fork_hash);
        assert_ne!(<[u8; 32]>::from(fork_hash), tip_hash);
        fork_chain.add_block(fork_blk5).unwrap();
        let fork_chain = Arc::new(RwLock::new(fork_chain));

        let mut rt1_restarted = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            persisted,
            Some(signers[0].clone()),
            Arc::new(AtomicU64::new(0)),
        )
        .with_feature_active_override(true);

        let refused = rt1_restarted
            .maybe_cast_vote(&fork_chain, &st1, None, None)
            .await;
        assert_eq!(
            refused,
            VoteCastOutcome::RefusedEquivocationGuard {
                tip_height: 5,
                last_voted_height: 5,
            }
        );

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_file(&p3);
    }

    #[tokio::test]
    async fn unfinalized_same_tip_rebroadcasts_cached_vote_and_recovers_after_restart() {
        let _vote_guard = super::BFT_VOTE_COUNTER_GUARD.lock().await;
        let signers = [test_signer(41), test_signer(42), test_signer(43)];
        let mut base_chain = make_chain_with_blocks(6);
        attach_three_producers(&mut base_chain, &signers);
        let tip_hash: [u8; 32] = base_chain.tip.into();
        let chain = Arc::new(RwLock::new(base_chain));
        let (st, path) = temp_storage();

        let mut rt = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            Some(signers[0].clone()),
            Arc::new(AtomicU64::new(0)),
        )
        .with_feature_active_override(true);

        let VoteCastOutcome::Voted { vote: first_vote, .. } =
            rt.maybe_cast_vote(&chain, &st, None, None).await
        else {
            panic!("must cast initial vote");
        };

        // Immediately polling again is throttled.
        assert_eq!(
            rt.maybe_cast_vote(&chain, &st, None, None).await,
            VoteCastOutcome::AlreadyVotedOrFinalized
        );

        // Once the rebroadcast interval elapses while height 6 is still unfinalized,
        // the exact same cached vote is returned without equivocation.
        rt.last_signed_vote = Some((
            first_vote.clone(),
            std::time::Instant::now() - VOTE_REBROADCAST_INTERVAL - Duration::from_millis(50),
        ));
        let VoteCastOutcome::Voted {
            vote: rebroadcast_vote,
            certificate,
        } = rt.maybe_cast_vote(&chain, &st, None, None).await
        else {
            panic!("must rebroadcast cached vote after interval");
        };
        assert_eq!(rebroadcast_vote, first_vote);
        assert!(certificate.is_none());

        // Simulating a clean restart where META_BFT_LAST_VOTED holds (6, tip_hash)
        // and height 6 is still unfinalized: re-signs the identical block cleanly.
        let persisted = st.read().await.load_bft_last_voted().unwrap();
        assert_eq!(persisted, Some((6, tip_hash)));
        let mut rt_restarted = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            persisted,
            Some(signers[0].clone()),
            Arc::new(AtomicU64::new(0)),
        )
        .with_feature_active_override(true);
        let VoteCastOutcome::Voted {
            vote: recovered_vote,
            ..
        } = rt_restarted.maybe_cast_vote(&chain, &st, None, None).await
        else {
            panic!("restarted node on same unfinalized tip must recover vote");
        };
        assert_eq!(recovered_vote, first_vote);

        // Once height 6 is finalized, polling returns AlreadyVotedOrFinalized immediately.
        chain.write().await.set_finalized_height(6);
        assert_eq!(
            rt_restarted.maybe_cast_vote(&chain, &st, None, None).await,
            VoteCastOutcome::AlreadyVotedOrFinalized
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn snapshot_finality_wait_fast_paths_when_bft_inert_or_already_finalized() {
        let chain = Arc::new(RwLock::new(make_chain_with_blocks(5)));
        let start = std::time::Instant::now();
        crate::routes::snapshot::wait_for_snapshot_tip_finalized(&chain, Duration::from_secs(2))
            .await;
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "inert BFT (finalized == 0) must return immediately without waiting"
        );

        chain.write().await.set_finalized_height(5);
        let start2 = std::time::Instant::now();
        crate::routes::snapshot::wait_for_snapshot_tip_finalized(&chain, Duration::from_secs(2))
            .await;
        assert!(
            start2.elapsed() < Duration::from_millis(100),
            "already-finalized tip must return immediately"
        );
    }

    #[tokio::test]
    async fn snapshot_finality_wait_wakes_when_finality_catches_up_and_bounds_stall() {
        let chain = Arc::new(RwLock::new(make_chain_with_blocks(10)));
        chain.write().await.set_finalized_height(9);

        let chain_bg = Arc::clone(&chain);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            chain_bg.write().await.set_finalized_height(10);
        });

        let start = std::time::Instant::now();
        crate::routes::snapshot::wait_for_snapshot_tip_finalized(&chain, Duration::from_secs(2))
            .await;
        assert_eq!(chain.read().await.finalized_height(), 10);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "wait should return promptly once finality reaches tip"
        );

        // Now advance tip without finality and verify wait bounds cleanly.
        {
            let mut c = chain.write().await;
            let mut blk = Block::new(1, c.tip, Vec::new(), 1, 11);
            let h = blk.calculate_hash();
            blk.set_hash(h);
            c.add_block(blk).unwrap();
        }
        let start_stall = std::time::Instant::now();
        crate::routes::snapshot::wait_for_snapshot_tip_finalized(
            &chain,
            Duration::from_millis(250),
        )
        .await;
        assert!(start_stall.elapsed() >= Duration::from_millis(200));
        assert!(start_stall.elapsed() < Duration::from_secs(1));
        assert_eq!(chain.read().await.finalized_height(), 10);
    }

    #[tokio::test]
    async fn hybrid_signer_prestages_classical_and_casts_mldsa65_bft_votes_in_hybrid_committee() {
        let _vote_guard = super::BFT_VOTE_COUNTER_GUARD.lock().await;
        use wrfcoin_consensus_engines::TaggedFinalityValidator;
        use wrfcoin_shared_protocol::crypto::chain_binding::{
            FeatureSchedule, install_feature_schedule,
        };
        use wrfcoin_shared_protocol::crypto::signer::SoftwareMlDsa65Signer;

        install_feature_schedule(
            FeatureSchedule::from_entries(vec![(
                ConsensusFeature::PqHybridSigV1.name().to_string(),
                1,
            )])
            .expect("valid schedule"),
        );

        let classical = [test_signer(61), test_signer(62), test_signer(63)];
        let hybrids: [Arc<HybridCompositeSigner>; 3] = [
            Arc::new(
                HybridCompositeSigner::new(
                    classical[0].clone(),
                    Arc::new(SoftwareMlDsa65Signer::from_seed([0xA1; 32], "test-pq-1")),
                )
                .unwrap(),
            ),
            Arc::new(
                HybridCompositeSigner::new(
                    classical[1].clone(),
                    Arc::new(SoftwareMlDsa65Signer::from_seed([0xA2; 32], "test-pq-2")),
                )
                .unwrap(),
            ),
            Arc::new(
                HybridCompositeSigner::new(
                    classical[2].clone(),
                    Arc::new(SoftwareMlDsa65Signer::from_seed([0xA3; 32], "test-pq-3")),
                )
                .unwrap(),
            ),
        ];

        let mut base_chain = make_chain_with_blocks(5);
        attach_three_producers(&mut base_chain, &classical);
        let tip_hash: [u8; 32] = base_chain.tip.into();
        let genesis_bytes: [u8; 32] = {
            let b1 = base_chain.block_at_height(1).unwrap();
            b1.hash.unwrap_or_else(|| b1.calculate_hash()).into()
        };
        // The gadgets below are built by hand with hybrid keys; mark them as
        // built for the chain's in-force producer set so they are not rebuilt.
        let hybrid_set_hash: Option<[u8; 32]> = base_chain
            .state
            .producer_set_history
            .last()
            .map(|set| set.producer_set_hash().into());
        let chain = Arc::new(RwLock::new(base_chain));

        // 1. Pre-staging check: during a classical epoch, a node configured with
        //    both classical and hybrid signers transparently casts valid 0x01
        //    classical votes so envelopes can be deployed with zero downtime.
        let (st_pre, p_pre) = temp_storage();
        let mut rt_pre = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            Some(classical[0].clone()),
            Arc::new(AtomicU64::new(0)),
        )
        .with_hybrid_signer(Some(hybrids[0].clone()))
        .with_feature_active_override(true);
        let VoteCastOutcome::Voted { vote: pre_vote, .. } =
            rt_pre.maybe_cast_vote(&chain, &st_pre, None, None).await
        else {
            panic!("pre-staged hybrid node must cast classical vote during classical epoch");
        };
        assert_eq!(pre_vote.signature.suite(), CryptoSuiteId::Ed25519);
        let _ = std::fs::remove_file(&p_pre);

        // 2. Hybrid epoch check: when the committee registers hybrid 0x10 keys,
        //    all 3 nodes emit 0x10 HybridEd25519MlDsa65 votes, form a 3/3
        //    certificate over v2 wire framing, and finalize on a follower.
        let hybrid_validators = vec![
            TaggedFinalityValidator::new(
                "producer-1",
                100,
                hybrids[0].tagged_public_key().clone(),
            ),
            TaggedFinalityValidator::new(
                "producer-2",
                100,
                hybrids[1].tagged_public_key().clone(),
            ),
            TaggedFinalityValidator::new(
                "producer-3",
                100,
                hybrids[2].tagged_public_key().clone(),
            ),
        ];
        let scope = TaggedFinalityScope::new("888", "testnet", genesis_bytes);
        let make_hybrid_rt = |idx: usize,
                              bps: Arc<AtomicU64>,
                              tx: Option<FinalitySignalSender>| {
            let mut rt = BftFinalityRuntime::new(
                "888",
                "testnet",
                None,
                None,
                Some(classical[idx].clone()),
                bps,
            )
            .with_hybrid_signer(Some(hybrids[idx].clone()))
            .with_feature_active_override(true);
            let mut g = TaggedBftFinalityGadget::new(scope.clone(), 1, hybrid_validators.clone())
                .unwrap();
            if let Some(sink) = tx {
                g = g.with_finality_sink(sink);
            }
            g.set_reference_height(5);
            rt.active_set_hash = hybrid_set_hash;
            rt.gadget = Some(g);
            rt
        };

        let (st1, p1) = temp_storage();
        let (st2, p2) = temp_storage();
        let (st3, p3) = temp_storage();
        let (tx1, mut rx1) =
            wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let (tx4, mut rx4) =
            wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let bps1 = Arc::new(AtomicU64::new(0));
        let bps4 = Arc::new(AtomicU64::new(0));

        let mut rt1 = make_hybrid_rt(0, bps1.clone(), Some(tx1.clone()));
        let mut rt2 = make_hybrid_rt(1, Arc::new(AtomicU64::new(0)), None);
        let mut rt3 = make_hybrid_rt(2, Arc::new(AtomicU64::new(0)), None);
        let mut rt4 = BftFinalityRuntime::new("888", "testnet", None, None, None, bps4.clone())
            .with_feature_active_override(true);
        let mut g4 = TaggedBftFinalityGadget::new(scope.clone(), 1, hybrid_validators.clone())
            .unwrap()
            .with_finality_sink(tx4.clone());
        g4.set_reference_height(5);
        rt4.active_set_hash = hybrid_set_hash;
        rt4.gadget = Some(g4);

        let VoteCastOutcome::Voted { vote: v1, .. } =
            rt1.maybe_cast_vote(&chain, &st1, None, Some(&tx1)).await
        else {
            panic!("hybrid producer 1 must vote");
        };
        let VoteCastOutcome::Voted { vote: v2, .. } =
            rt2.maybe_cast_vote(&chain, &st2, None, None).await
        else {
            panic!("hybrid producer 2 must vote");
        };
        let VoteCastOutcome::Voted { vote: v3, .. } =
            rt3.maybe_cast_vote(&chain, &st3, None, None).await
        else {
            panic!("hybrid producer 3 must vote");
        };

        assert_eq!(v1.signature.suite(), CryptoSuiteId::HybridEd25519MlDsa65);
        assert_eq!(v2.signature.suite(), CryptoSuiteId::HybridEd25519MlDsa65);
        assert_eq!(v3.signature.suite(), CryptoSuiteId::HybridEd25519MlDsa65);
        assert_eq!(v1.voter_key_id, hybrids[0].tagged_public_key().key_id());

        let out2 = rt1
            .handle_inbound_vote("peer-2", &v2.to_wire().unwrap(), &chain, None, Some(&tx1))
            .await;
        assert_eq!(out2, InboundVoteOutcome::Accepted { certificate: None });

        let out3 = rt1
            .handle_inbound_vote("peer-3", &v3.to_wire().unwrap(), &chain, None, Some(&tx1))
            .await;
        let InboundVoteOutcome::Accepted {
            certificate: Some(cert),
        } = out3
        else {
            panic!("3/3 hybrid votes must finalize height 5");
        };
        assert_eq!(cert.block_height, 5);
        assert_eq!(cert.votes.len(), 3);
        assert_eq!(bps1.load(Ordering::Relaxed), 10_000);
        let sig1 = rx1.try_recv().expect("rt1 must emit hybrid FinalitySignal");
        assert_eq!(sig1.height, 5);
        assert_eq!(sig1.block_hash, tip_hash);

        let cert_out = rt4
            .handle_inbound_cert("peer-1", &cert.to_wire().unwrap(), &chain, None, Some(&tx4))
            .await;
        assert_eq!(
            cert_out,
            InboundCertOutcome::Accepted {
                block_height: 5,
                participation_bps: 10_000,
            }
        );
        let sig4 = rx4
            .try_recv()
            .expect("follower rt4 must emit FinalitySignal from hybrid cert");
        assert_eq!(sig4.height, 5);
        assert_eq!(sig4.block_hash, tip_hash);

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_file(&p3);
    }

    #[tokio::test]
    async fn duplicate_inbound_vote_does_not_inflate_received_metric() {
        let _vote_guard = super::BFT_VOTE_COUNTER_GUARD.lock().await;
        let signers = [test_signer(81), test_signer(82), test_signer(83)];
        let mut base = make_chain_with_blocks(5);
        attach_three_producers(&mut base, &signers);
        let tip_hash: [u8; 32] = base.tip.into();
        let chain = Arc::new(RwLock::new(base));

        let (tx, _rx) = wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
        let mut rt = BftFinalityRuntime::new(
            "888",
            "testnet",
            None,
            None,
            None,
            Arc::new(AtomicU64::new(0)),
        )
        .with_feature_active_override(true);
        assert!(rt.sync_committee(&*chain.read().await, None, None));
        let committee = rt.gadget.as_ref().expect("committee synced");
        let vote_wire = vote_for(committee, &signers[0], 5, tip_hash).to_wire().unwrap();

        let before = CORE_METRICS.bft_finality_votes_received_total.get();

        let out1 = rt.handle_inbound_vote("peer-1", &vote_wire, &chain, None, Some(&tx)).await;
        assert_eq!(out1, InboundVoteOutcome::Accepted { certificate: None });
        let after_first = CORE_METRICS.bft_finality_votes_received_total.get();
        assert_eq!(
            after_first,
            before + 1,
            "first accepted vote must increment bft_finality_votes_received_total by 1"
        );

        let out2 = rt.handle_inbound_vote("peer-1", &vote_wire, &chain, None, Some(&tx)).await;
        assert_eq!(out2, InboundVoteOutcome::Accepted { certificate: None });
        let after_dup = CORE_METRICS.bft_finality_votes_received_total.get();

        assert_eq!(
            after_dup, after_first,
            "duplicate vote must not increment bft_finality_votes_received_total"
        );
    }
}
