//! Governance implementation mechanisms
//!
//! This module provides the implementation mechanisms for governance proposals.

#[cfg(feature = "governance")]
use super::GovernanceArithmeticError;
use crate::governance::proposal::{Proposal, ProposalType};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use log::info;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Interface for governance implementation mechanisms
#[async_trait]
pub trait GovernanceImplementor: Send + Sync {
    /// Implement a successful proposal
    async fn implement_proposal(&mut self, proposal: &Proposal) -> Result<()>;

    /// Check the implementation status of a proposal
    async fn check_implementation_status(&self, proposal_id: &str) -> Result<ImplementationStatus>;
}

/// Status of proposal implementation
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImplementationStatus {
    /// Proposal has not been implemented yet
    NotImplemented,

    /// Proposal is being implemented
    InProgress,

    /// Proposal has been fully implemented
    Implemented,

    /// Implementation failed
    Failed(String),
}

/// Enum representing the proposal action to be taken
#[derive(Debug)]
enum ProposalAction {
    ParameterChange(String, String),
    ProtocolUpgrade(String, String),
    FundingProposal(String, u64),
    Text,
}

/// Automatic implementation mechanism
pub struct AutomaticImplementation {
    /// Parameters that can be changed via governance
    parameters: HashMap<String, String>,

    /// Protocol versions
    protocol_versions: HashMap<String, String>,

    /// Implementation status of proposals
    implementation_status: HashMap<String, ImplementationStatus>,

    /// Lock for synchronization
    lock: Arc<Mutex<()>>,
}

impl AutomaticImplementation {
    /// Create a new automatic implementation mechanism
    pub fn new() -> Self {
        Self {
            parameters: HashMap::new(),
            protocol_versions: HashMap::new(),
            implementation_status: HashMap::new(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Set a parameter value
    pub fn set_parameter(&mut self, name: String, value: String) {
        self.parameters.insert(name, value);
    }

    /// Get a parameter value
    pub fn get_parameter(&self, name: &str) -> Option<String> {
        self.parameters.get(name).cloned()
    }

    /// Add a protocol version
    pub fn add_protocol_version(&mut self, version: String, code_hash: String) {
        self.protocol_versions.insert(version, code_hash);
    }

    /// Get a protocol version code hash
    pub fn get_protocol_version(&self, version: &str) -> Option<String> {
        self.protocol_versions.get(version).cloned()
    }
}

#[async_trait]
impl GovernanceImplementor for AutomaticImplementation {
    async fn implement_proposal(&mut self, proposal: &Proposal) -> Result<()> {
        // First, check if proposal has already been implemented
        {
            let _status_guard = self.lock.lock().await;
            if let Some(status) = self.implementation_status.get(&proposal.id) {
                if status == &ImplementationStatus::Implemented {
                    return Ok(());
                }
            }
            // Update status to in progress while still in this scope
            self.implementation_status
                .insert(proposal.id.clone(), ImplementationStatus::InProgress);
            // _status_guard is dropped here, releasing the lock
        }

        // Clone the data we need outside the lock to avoid borrow checker issues
        let proposal_action = match &proposal.proposal_type {
            ProposalType::ParameterChange { parameter, value } => {
                let param = parameter.clone();
                let val = value.clone();
                ProposalAction::ParameterChange(param, val)
            },

            ProposalType::ProtocolUpgrade {
                version,
                code_hash,
                activation_height: _,
            } => {
                let ver = version.clone();
                let hash = code_hash.clone();
                ProposalAction::ProtocolUpgrade(ver, hash)
            },

            ProposalType::FundingProposal {
                recipient,
                amount,
                purpose: _,
            } => {
                let recip = recipient.clone();
                let amt = *amount;
                ProposalAction::FundingProposal(recip, amt)
            },

            ProposalType::Text { content: _ } => ProposalAction::Text,
        };

        // Implement the proposal based on its action
        match proposal_action {
            ProposalAction::ParameterChange(parameter, value) => {
                info!("Implementing parameter change: {} = {}", parameter, value);
                self.set_parameter(parameter, value);
            },

            ProposalAction::ProtocolUpgrade(version, code_hash) => {
                info!("Implementing protocol upgrade to version {}", version);
                self.add_protocol_version(version, code_hash);
                // Protocol upgrades typically require more complex logic in a real implementation
            },

            ProposalAction::FundingProposal(recipient, amount) => {
                info!(
                    "Implementing funding proposal: {} tokens to {}",
                    amount, recipient
                );
                // Funding proposals would actually transfer tokens in a real implementation
                // For now, we just log the action
            },

            ProposalAction::Text => {
                // Text proposals don't require implementation
                info!("Text proposal does not require implementation");
            },
        }

        // Update status to implemented
        self.implementation_status
            .insert(proposal.id.clone(), ImplementationStatus::Implemented);

        Ok(())
    }

    async fn check_implementation_status(&self, proposal_id: &str) -> Result<ImplementationStatus> {
        self.implementation_status
            .get(proposal_id)
            .cloned()
            .ok_or_else(|| anyhow!("No implementation status found for proposal"))
    }
}

/// Delayed implementation mechanism
#[cfg(feature = "governance")]
pub struct DelayedImplementation<I = AutomaticImplementation> {
    /// Inner implementation
    inner: I,

    /// Proposals queued for implementation
    implementation_queue: Vec<(Proposal, u64)>, // (Proposal, implementation height)

    /// Current blockchain height
    current_height: u64,
}

#[cfg(feature = "governance")]
impl DelayedImplementation<AutomaticImplementation> {
    /// Create a new delayed implementation mechanism
    pub fn new(delay_blocks: u64) -> Self {
        Self::with_inner(delay_blocks, AutomaticImplementation::new())
    }
}

#[cfg(feature = "governance")]
impl<I: GovernanceImplementor> DelayedImplementation<I> {
    /// Create a delayed mechanism around any inner implementor.
    ///
    /// Note: `delay_blocks` is currently ignored; enqueue uses a fixed
    /// 100-block delay.
    pub fn with_inner(_delay_blocks: u64, inner: I) -> Self {
        Self {
            inner,
            implementation_queue: Vec::new(),
            current_height: 0,
        }
    }

    /// Ids currently queued, in queue order.
    pub fn queued_ids(&self) -> Vec<String> {
        self.implementation_queue
            .iter()
            .map(|(p, _)| p.id.clone())
            .collect()
    }

    /// Queued `(id, eligible_height)` pairs, in queue order.
    pub fn queued(&self) -> Vec<(String, u64)> {
        self.implementation_queue
            .iter()
            .map(|(p, h)| (p.id.clone(), *h))
            .collect()
    }

    /// Update the current blockchain height
    pub fn update_height(&mut self, height: u64) {
        self.current_height = height;
    }

    /// Process the implementation queue.
    ///
    /// An item leaves the queue only AFTER its implementation succeeded, so a
    /// failure or a cancelled (dropped) future keeps the item queued with its
    /// original id and eligibility height. Items run in queue order; on the
    /// first failure the error is returned, items already applied stay applied
    /// (and removed), and the failed and later items stay queued for retry.
    /// Implementors should be idempotent per proposal id (as
    /// `AutomaticImplementation` is), because a future cancelled after a side
    /// effect but before this removal will be retried.
    pub async fn process_queue(&mut self) -> Result<Vec<String>> {
        let mut implemented = Vec::new();

        // Find proposals that are ready to be implemented
        let ready_proposals = self
            .implementation_queue
            .iter()
            .filter(|(_, height)| *height <= self.current_height)
            .map(|(proposal, _)| proposal.id.clone())
            .collect::<Vec<_>>();

        // Implement each ready proposal, matching eligibility height during lookup
        // so an earlier-enqueued but later-due duplicate ID cannot run prematurely.
        for proposal_id in &ready_proposals {
            if let Some(pos) = self
                .implementation_queue
                .iter()
                .position(|(p, h)| p.id == *proposal_id && *h <= self.current_height)
            {
                let proposal = self.implementation_queue[pos].0.clone();
                self.inner.implement_proposal(&proposal).await?;
                self.implementation_queue.remove(pos);
                implemented.push(proposal_id.clone());
            }
        }

        Ok(implemented)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::governance::proposal::{Proposal, ProposalStatus, ProposalType};
    use chrono::Utc;

    fn text_proposal(id: &str, proposer: &str) -> Proposal {
        let now = Utc::now();
        Proposal::new(
            id.to_string(),
            proposer.to_string(),
            "title".to_string(),
            "desc".to_string(),
            ProposalType::Text { content: "signal".to_string() },
            now,
            now + chrono::Duration::days(7),
            0,
        )
    }

    fn param_proposal(id: &str, param: &str, value: &str) -> Proposal {
        let now = Utc::now();
        Proposal::new(
            id.to_string(),
            "proposer".to_string(),
            "param change".to_string(),
            "desc".to_string(),
            ProposalType::ParameterChange {
                parameter: param.to_string(),
                value: value.to_string(),
            },
            now,
            now + chrono::Duration::days(7),
            0,
        )
    }

    #[test]
    fn set_and_get_parameter_roundtrip() {
        let mut imp = AutomaticImplementation::new();
        imp.set_parameter("max_tx_per_block".to_string(), "500".to_string());
        assert_eq!(imp.get_parameter("max_tx_per_block"), Some("500".to_string()));
        assert_eq!(imp.get_parameter("unknown"), None);
    }

    #[test]
    fn set_parameter_overwrites_previous() {
        let mut imp = AutomaticImplementation::new();
        imp.set_parameter("fee".to_string(), "100".to_string());
        imp.set_parameter("fee".to_string(), "200".to_string());
        assert_eq!(imp.get_parameter("fee"), Some("200".to_string()));
    }

    #[test]
    fn add_and_get_protocol_version() {
        let mut imp = AutomaticImplementation::new();
        imp.add_protocol_version("v2.0".to_string(), "deadbeef".to_string());
        assert_eq!(imp.get_protocol_version("v2.0"), Some("deadbeef".to_string()));
        assert_eq!(imp.get_protocol_version("v3.0"), None);
    }

    #[tokio::test]
    async fn implement_parameter_change_proposal_applies_param() {
        let mut imp = AutomaticImplementation::new();
        let proposal = param_proposal("p1", "block_time", "12");
        imp.implement_proposal(&proposal).await.unwrap();

        assert_eq!(imp.get_parameter("block_time"), Some("12".to_string()));

        let status = imp.check_implementation_status("p1").await.unwrap();
        assert_eq!(status, ImplementationStatus::Implemented);
    }

    #[tokio::test]
    async fn implement_text_proposal_marks_implemented() {
        let mut imp = AutomaticImplementation::new();
        let proposal = text_proposal("p2", "alice");
        imp.implement_proposal(&proposal).await.unwrap();

        let status = imp.check_implementation_status("p2").await.unwrap();
        assert_eq!(status, ImplementationStatus::Implemented);
    }

    #[tokio::test]
    async fn implement_same_proposal_twice_is_idempotent() {
        let mut imp = AutomaticImplementation::new();
        let proposal = param_proposal("p3", "fee", "99");
        imp.implement_proposal(&proposal).await.unwrap();
        // Second call should succeed without double-applying
        imp.implement_proposal(&proposal).await.unwrap();

        assert_eq!(imp.get_parameter("fee"), Some("99".to_string()));
        let status = imp.check_implementation_status("p3").await.unwrap();
        assert_eq!(status, ImplementationStatus::Implemented);
    }

    #[tokio::test]
    async fn check_status_unknown_proposal_returns_error() {
        let imp = AutomaticImplementation::new();
        assert!(imp.check_implementation_status("nonexistent").await.is_err());
    }
}

#[cfg(feature = "governance")]
#[async_trait]
impl<I: GovernanceImplementor> GovernanceImplementor for DelayedImplementation<I> {
    async fn implement_proposal(&mut self, proposal: &Proposal) -> Result<()> {
        // Queue the proposal for implementation at a future height
        let implementation_height = self
            .current_height
            .checked_add(100)
            .ok_or(GovernanceArithmeticError::ImplementationHeightOverflow)?;
        self.implementation_queue
            .push((proposal.clone(), implementation_height));

        Ok(())
    }

    async fn check_implementation_status(&self, proposal_id: &str) -> Result<ImplementationStatus> {
        // Only definitive inner outcomes short-circuit the queue check. If the
        // inner implementor reports NotImplemented (or errors), a queued proposal
        // must still report InProgress without mutating the queue.
        match self.inner.check_implementation_status(proposal_id).await {
            Ok(ImplementationStatus::Implemented) => return Ok(ImplementationStatus::Implemented),
            Ok(ImplementationStatus::Failed(reason)) => {
                return Ok(ImplementationStatus::Failed(reason));
            }
            Ok(ImplementationStatus::InProgress) => return Ok(ImplementationStatus::InProgress),
            Ok(ImplementationStatus::NotImplemented) | Err(_) => {}
        }

        if self
            .implementation_queue
            .iter()
            .any(|(p, _)| p.id == proposal_id)
        {
            return Ok(ImplementationStatus::InProgress);
        }

        Ok(ImplementationStatus::NotImplemented)
    }
}

#[cfg(all(test, feature = "governance"))]
mod delayed_queue_tests {
    use super::*;
    use crate::governance::proposal::{Proposal, ProposalType};
    use chrono::Utc;
    use std::collections::HashSet;

    fn prop(id: &str) -> Proposal {
        let now = chrono::TimeZone::timestamp_opt(&Utc, 1_700_000_000, 0).unwrap();
        Proposal::new(
            id.to_string(),
            "proposer".to_string(),
            "t".to_string(),
            "d".to_string(),
            ProposalType::Text { content: "x".to_string() },
            now,
            now + chrono::Duration::days(7),
            0,
        )
    }

    /// Test-only fallible implementor: fails for ids in `fail`, records applies.
    #[derive(Default)]
    struct Flaky {
        fail: HashSet<String>,
        applied: Vec<String>,
    }

    #[async_trait]
    impl GovernanceImplementor for Flaky {
        async fn implement_proposal(&mut self, p: &Proposal) -> Result<()> {
            if self.fail.contains(&p.id) {
                return Err(anyhow!("injected failure for {}", p.id));
            }
            if !self.applied.contains(&p.id) {
                self.applied.push(p.id.clone());
            }
            Ok(())
        }
        async fn check_implementation_status(&self, _id: &str) -> Result<ImplementationStatus> {
            Ok(ImplementationStatus::NotImplemented)
        }
    }

    async fn queue_three() -> DelayedImplementation<Flaky> {
        let mut d = DelayedImplementation::with_inner(0, Flaky::default());
        for id in ["p1", "p2", "p3"] {
            d.implement_proposal(&prop(id)).await.unwrap();
        }
        d.update_height(100);
        d
    }

    #[tokio::test]
    async fn failed_attempt_keeps_item_id_and_eligibility_then_retry_applies_once() {
        let mut d = queue_three().await;
        d.inner.fail.insert("p2".to_string());
        let before = d.queued();

        let err = d.process_queue().await.unwrap_err();
        assert!(err.to_string().contains("p2"));
        // p1 succeeded and left the queue; p2 (failed) and p3 (pending) remain, in order,
        // with their original eligibility heights.
        let after = d.queued();
        assert_eq!(after, before[1..].to_vec(), "failed/pending items must keep id+height+order");
        assert_eq!(d.inner.applied, vec!["p1"]);

        d.inner.fail.clear();
        let done = d.process_queue().await.unwrap();
        assert_eq!(done, vec!["p2", "p3"]);
        assert_eq!(d.inner.applied, vec!["p1", "p2", "p3"], "each applied exactly once");
        assert!(d.queued_ids().is_empty());
        // nothing is replayed on a further pass
        assert!(d.process_queue().await.unwrap().is_empty());
        assert_eq!(d.inner.applied, vec!["p1", "p2", "p3"]);
    }

    #[tokio::test]
    async fn first_item_failure_loses_nothing() {
        let mut d = queue_three().await;
        d.inner.fail.insert("p1".to_string());
        let before = d.queued();
        assert!(d.process_queue().await.is_err());
        assert_eq!(d.queued(), before);
        assert!(d.inner.applied.is_empty());
    }

    #[tokio::test]
    async fn not_yet_eligible_items_are_untouched() {
        let mut d = queue_three().await;
        d.update_height(99); // all queued at height 100
        assert!(d.process_queue().await.unwrap().is_empty());
        assert_eq!(d.queued_ids(), vec!["p1", "p2", "p3"]);
    }

    #[tokio::test]
    async fn cancelled_attempt_keeps_the_item() {
        use std::time::Duration;
        struct Slow;
        #[async_trait]
        impl GovernanceImplementor for Slow {
            async fn implement_proposal(&mut self, _p: &Proposal) -> Result<()> {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(())
            }
            async fn check_implementation_status(&self, _i: &str) -> Result<ImplementationStatus> {
                Ok(ImplementationStatus::NotImplemented)
            }
        }
        let mut d = DelayedImplementation::with_inner(0, Slow);
        d.implement_proposal(&prop("p1")).await.unwrap();
        d.update_height(100);
        let before = d.queued();
        let r = tokio::time::timeout(Duration::from_millis(20), d.process_queue()).await;
        assert!(r.is_err(), "attempt must be cancelled by the timeout");
        assert_eq!(d.queued(), before, "cancelled attempt must not drop the item");
    }

    #[tokio::test]
    async fn default_automatic_path_still_drains_in_order() {
        let mut d = DelayedImplementation::new(5);
        for id in ["a", "b"] {
            d.implement_proposal(&prop(id)).await.unwrap();
        }
        d.update_height(100);
        assert_eq!(d.process_queue().await.unwrap(), vec!["a", "b"]);
        assert!(d.queued_ids().is_empty());
    }

    #[tokio::test]
    async fn enqueue_still_uses_literal_100_delay_characterization() {
        for requested_delay in [0u64, 1, 100] {
            let mut d = DelayedImplementation::new(requested_delay);
            d.update_height(10);
            d.implement_proposal(&prop("a")).await.unwrap();
            assert_eq!(
                d.queued(),
                vec![("a".to_string(), 110)],
                "requested delay_blocks={requested_delay} is currently ignored in favor of +100"
            );
        }
        // Boundary characterization: u64::MAX - 50 + 100 overflows u64 (checked_add returns None).
        let boundary = u64::MAX - 50;
        assert_eq!(boundary.checked_add(100), None);
    }

    #[tokio::test]
    async fn queued_status_remains_in_progress_if_inner_status_lookup_errors() {
        let mut delayed = DelayedImplementation::new(100);
        delayed.implement_proposal(&prop("queued")).await.unwrap();
        let before = delayed.queued();
        assert_eq!(
            delayed.check_implementation_status("queued").await.unwrap(),
            ImplementationStatus::InProgress,
            "a transient inner status error must not hide a queued proposal"
        );
        assert_eq!(delayed.queued(), before);
    }

    #[tokio::test]
    async fn enqueue_rejects_unrepresentable_height_without_changing_queue() {
        let mut d = DelayedImplementation::new(100);
        d.update_height(u64::MAX - 100);
        d.implement_proposal(&prop("boundary")).await.unwrap();
        let before = d.queued();
        assert_eq!(before, vec![("boundary".to_string(), u64::MAX)]);

        d.update_height(u64::MAX - 99);
        let error = d.implement_proposal(&prop("too-late")).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<GovernanceArithmeticError>(),
            Some(&GovernanceArithmeticError::ImplementationHeightOverflow)
        );
        assert_eq!(d.queued(), before);
    }

    #[tokio::test]
    async fn status_distinguishes_queued_failed_and_completed_without_mutating_queue() {
        use std::collections::HashMap;
        #[derive(Default)]
        struct StatusMock {
            statuses: HashMap<String, ImplementationStatus>,
        }
        #[async_trait]
        impl GovernanceImplementor for StatusMock {
            async fn implement_proposal(&mut self, _p: &Proposal) -> Result<()> {
                Ok(())
            }
            async fn check_implementation_status(&self, id: &str) -> Result<ImplementationStatus> {
                Ok(self
                    .statuses
                    .get(id)
                    .cloned()
                    .unwrap_or(ImplementationStatus::NotImplemented))
            }
        }
        let mut inner = StatusMock::default();
        inner
            .statuses
            .insert("done".to_string(), ImplementationStatus::Implemented);
        inner
            .statuses
            .insert("bad".to_string(), ImplementationStatus::Failed("boom".to_string()));
        let mut d = DelayedImplementation::with_inner(0, inner);
        d.implement_proposal(&prop("queued")).await.unwrap();
        let before = d.queued();

        assert_eq!(
            d.check_implementation_status("queued").await.unwrap(),
            ImplementationStatus::InProgress
        );
        assert_eq!(
            d.check_implementation_status("done").await.unwrap(),
            ImplementationStatus::Implemented
        );
        assert_eq!(
            d.check_implementation_status("bad").await.unwrap(),
            ImplementationStatus::Failed("boom".to_string())
        );
        assert_eq!(
            d.check_implementation_status("unknown").await.unwrap(),
            ImplementationStatus::NotImplemented
        );
        assert_eq!(d.queued(), before, "status queries must not mutate queue");
    }

    #[tokio::test]
    async fn duplicate_proposal_ids_enqueue_both_and_preserve_order_on_failed_retry() {
        let mut d = DelayedImplementation::with_inner(0, Flaky::default());
        let p_first = prop("dup");
        let now = chrono::TimeZone::timestamp_opt(&Utc, 1_700_000_000, 0).unwrap();
        let p_diff = Proposal::new(
            "dup".to_string(),
            "other-proposer".to_string(),
            "different".to_string(),
            "different payload".to_string(),
            ProposalType::ParameterChange {
                parameter: "k".to_string(),
                value: "v".to_string(),
            },
            now,
            now + chrono::Duration::days(7),
            0,
        );
        d.implement_proposal(&p_first).await.unwrap();
        d.implement_proposal(&p_first).await.unwrap();
        d.implement_proposal(&p_diff).await.unwrap();
        assert_eq!(d.queued().len(), 3);
        d.update_height(100);

        d.inner.fail.insert("dup".to_string());
        let before = d.queued();
        assert!(d.process_queue().await.is_err());
        assert_eq!(d.queued(), before, "failed retry must preserve all entries and eligibility");

        d.inner.fail.clear();
        let drained = d.process_queue().await.unwrap();
        assert_eq!(drained, vec!["dup", "dup", "dup"]);
        assert!(d.queued().is_empty());
    }

    #[tokio::test]
    async fn cancelled_after_durable_receipt_replays_side_effect_twice_if_inner_not_idempotent() {
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        struct NonIdempotentAfterReceipt {
            receipts: Arc<Mutex<Vec<String>>>,
        }
        #[async_trait]
        impl GovernanceImplementor for NonIdempotentAfterReceipt {
            async fn implement_proposal(&mut self, p: &Proposal) -> Result<()> {
                // Simulate persisting a durable effect receipt before yielding/dropping.
                self.receipts.lock().unwrap().push(p.id.clone());
                if self.receipts.lock().unwrap().len() == 1 {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                }
                Ok(())
            }
            async fn check_implementation_status(&self, _id: &str) -> Result<ImplementationStatus> {
                Ok(ImplementationStatus::NotImplemented)
            }
        }

        let receipts = Arc::new(Mutex::new(Vec::new()));
        let mut d = DelayedImplementation::with_inner(
            0,
            NonIdempotentAfterReceipt {
                receipts: Arc::clone(&receipts),
            },
        );
        d.implement_proposal(&prop("p-receipt")).await.unwrap();
        d.update_height(100);

        let r = tokio::time::timeout(Duration::from_millis(20), d.process_queue()).await;
        assert!(r.is_err(), "first attempt cancelled after recording receipt");
        assert_eq!(d.queued_ids(), vec!["p-receipt"], "item stays queued after cancellation");

        // Replaying the queue without inner idempotency applies the effect a second time.
        let done = d.process_queue().await.unwrap();
        assert_eq!(done, vec!["p-receipt"]);
        assert_eq!(receipts.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn duplicate_id_only_executes_eligible_entry_and_keeps_later_due_entry_queued() {
        use std::sync::{Arc, Mutex};
        struct Recording {
            titles: Arc<Mutex<Vec<String>>>,
        }
        #[async_trait]
        impl GovernanceImplementor for Recording {
            async fn implement_proposal(&mut self, p: &Proposal) -> Result<()> {
                self.titles.lock().unwrap().push(p.title.clone());
                Ok(())
            }
            async fn check_implementation_status(&self, _id: &str) -> Result<ImplementationStatus> {
                Ok(ImplementationStatus::NotImplemented)
            }
        }
        let titles = Arc::new(Mutex::new(Vec::new()));
        let mut d = DelayedImplementation::with_inner(
            0,
            Recording {
                titles: Arc::clone(&titles),
            },
        );
        let now = chrono::TimeZone::timestamp_opt(&Utc, 1_700_000_000, 0).unwrap();
        let make = |title: &str| {
            Proposal::new(
                "same-id".to_string(),
                "proposer".to_string(),
                title.to_string(),
                "desc".to_string(),
                ProposalType::Text {
                    content: title.to_string(),
                },
                now,
                now + chrono::Duration::days(7),
                0,
            )
        };
        // Enqueue A at height 100 -> eligible at 200.
        d.update_height(100);
        d.implement_proposal(&make("entry-A-due-200")).await.unwrap();
        // Roll back to 90 and enqueue B -> eligible at 190.
        d.update_height(90);
        d.implement_proposal(&make("entry-B-due-190")).await.unwrap();

        d.update_height(190);
        let done = d.process_queue().await.unwrap();
        assert_eq!(done, vec!["same-id"]);
        assert_eq!(*titles.lock().unwrap(), vec!["entry-B-due-190"]);
        assert_eq!(d.queued(), vec![("same-id".to_string(), 200)]);
    }
}
