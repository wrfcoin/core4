use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use super::types::{BridgeMessage, RelayMessageStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayQueueConfig {
    pub max_retries: u32,
}

impl Default for RelayQueueConfig {
    fn default() -> Self {
        Self { max_retries: 3 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedRelayMessage {
    pub message: BridgeMessage,
    pub enqueued_at: i64,
    pub last_updated_at: i64,
    pub attempts: u32,
    pub status: RelayMessageStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// In-flight queue tracking message IDs through pending, processing, retry, and
/// terminal states. Note: callbacks trust the owner of a dequeued
/// [`QueuedRelayMessage`] to pass it back unchanged; `in_flight` tracks the
/// active `(message_id, attempt)` so stale or duplicated callbacks from cloned
/// items cannot corrupt state.
pub struct RelayQueue {
    config: RelayQueueConfig,
    queue: VecDeque<QueuedRelayMessage>,
    pending_ids: FxHashSet<String>,
    in_flight: FxHashMap<String, u32>,
    processed_ids: FxHashSet<String>,
}

impl RelayQueue {
    pub fn new(config: RelayQueueConfig) -> Self {
        Self {
            config,
            queue: VecDeque::new(),
            pending_ids: FxHashSet::default(),
            in_flight: FxHashMap::default(),
            processed_ids: FxHashSet::default(),
        }
    }

    pub fn enqueue(&mut self, message: BridgeMessage, now_ts: i64) -> bool {
        let id = message.message_id.clone();
        if self.pending_ids.contains(&id)
            || self.in_flight.contains_key(&id)
            || self.processed_ids.contains(&id)
        {
            return false;
        }
        self.pending_ids.insert(id);
        self.queue.push_back(QueuedRelayMessage {
            message,
            enqueued_at: now_ts,
            last_updated_at: now_ts,
            attempts: 0,
            status: RelayMessageStatus::Pending,
            last_error: None,
        });
        true
    }

    pub fn dequeue_for_processing(&mut self, now_ts: i64) -> Option<QueuedRelayMessage> {
        let mut item = self.queue.pop_front()?;
        self.pending_ids.remove(&item.message.message_id);
        item.status = RelayMessageStatus::Processing;
        item.last_updated_at = now_ts;
        item.attempts = item.attempts.saturating_add(1);
        self.in_flight
            .insert(item.message.message_id.clone(), item.attempts);
        Some(item)
    }

    pub fn mark_processed(&mut self, item: QueuedRelayMessage) {
        let id = &item.message.message_id;
        if self.in_flight.get(id).copied() != Some(item.attempts) {
            return;
        }
        self.in_flight.remove(id);
        self.processed_ids.insert(item.message.message_id);
    }

    pub fn mark_failed(&mut self, mut item: QueuedRelayMessage, error: String, now_ts: i64) {
        let id = &item.message.message_id;
        if self.in_flight.get(id).copied() != Some(item.attempts) {
            return;
        }
        self.in_flight.remove(id);
        item.last_error = Some(error);
        item.last_updated_at = now_ts;
        // attempts is already incremented by dequeue_for_processing before this is called.
        // Using `>` ensures the message is retried up to `max_retries` times after the
        // first attempt (i.e. max_retries + 1 total attempts).
        // Exhaust the last representable attempt instead of reusing its ID.
        if item.attempts == u32::MAX || item.attempts > self.config.max_retries {
            item.status = RelayMessageStatus::Failed;
            self.processed_ids.insert(item.message.message_id);
            return;
        }
        item.status = RelayMessageStatus::Pending;
        let message_id = item.message.message_id.clone();
        self.pending_ids.insert(message_id);
        self.queue.push_back(item);
    }

    pub fn is_processed(&self, message_id: &str) -> bool {
        self.processed_ids.contains(message_id)
    }

    pub fn pending_len(&self) -> usize {
        self.queue.len()
    }
}

impl Default for RelayQueue {
    fn default() -> Self {
        Self::new(RelayQueueConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cross_chain::types::{BridgeMessageType, CrossChainDirection, CrossChainNetwork};

    fn sample_message(id_nonce: u64) -> BridgeMessage {
        BridgeMessage::new(
            CrossChainNetwork::Ethereum,
            CrossChainNetwork::Base,
            CrossChainDirection::Outbound,
            BridgeMessageType::Lock,
            "0xsender".to_string(),
            "0xrecipient".to_string(),
            10,
            id_nonce,
            1_700_000_000,
        )
    }

    #[test]
    fn last_representable_attempt_cannot_be_reissued() {
        let mut q = RelayQueue::new(RelayQueueConfig { max_retries: u32::MAX });
        assert!(q.enqueue(sample_message(9), 1));
        q.queue.front_mut().unwrap().attempts = u32::MAX - 2;
        let previous = q.dequeue_for_processing(2).unwrap();
        q.mark_failed(previous.clone(), "retry".into(), 3);
        let last = q.dequeue_for_processing(4).unwrap();
        assert_eq!(last.attempts, u32::MAX);
        q.mark_processed(previous);
        assert!(!q.is_processed(&last.message.message_id));
        q.mark_failed(last.clone(), "terminal".into(), 5);
        assert!(q.is_processed(&last.message.message_id));
        assert!(q.dequeue_for_processing(6).is_none());
        assert!(!q.enqueue(last.message, 7));
    }

    #[test]
    fn queue_deduplicates_message_ids() {
        let mut queue = RelayQueue::default();
        let message = sample_message(1);
        assert!(queue.enqueue(message.clone(), 10));
        assert!(!queue.enqueue(message, 11));
        assert_eq!(queue.pending_len(), 1);
    }

    #[test]
    fn failed_message_requeues_until_max_retries() {
        // max_retries: 2 means: 1 initial attempt + 2 retries = 3 total attempts.
        // After the 3rd attempt (attempts == 3 > max_retries == 2) the message is exhausted.
        let mut queue = RelayQueue::new(RelayQueueConfig { max_retries: 2 });
        let message = sample_message(2);
        assert!(queue.enqueue(message, 10));

        // Attempt 1 — requeued (attempts=1, 1 > 2 is false)
        let first = queue.dequeue_for_processing(11).unwrap();
        queue.mark_failed(first, "temporary".to_string(), 12);
        assert_eq!(queue.pending_len(), 1);

        // Attempt 2 — requeued (attempts=2, 2 > 2 is false)
        let second = queue.dequeue_for_processing(13).unwrap();
        queue.mark_failed(second, "temporary".to_string(), 14);
        assert_eq!(queue.pending_len(), 1);

        // Attempt 3 — exhausted (attempts=3, 3 > 2 is true)
        let third = queue.dequeue_for_processing(15).unwrap();
        let id = third.message.message_id.clone();
        queue.mark_failed(third, "permanent".to_string(), 16);

        assert!(queue.is_processed(&id));
        assert_eq!(queue.pending_len(), 0);
    }

    #[test]
    fn dequeued_id_rejected_while_in_flight_and_stale_callbacks_ignored() {
        let mut queue = RelayQueue::new(RelayQueueConfig { max_retries: 2 });
        let msg = sample_message(99);
        let id = msg.message_id.clone();
        assert!(queue.enqueue(msg.clone(), 10));

        // Attempt 1 dequeued: duplicate enqueue while processing MUST fail.
        let attempt1 = queue.dequeue_for_processing(11).unwrap();
        let attempt1_clone = attempt1.clone();
        assert!(!queue.enqueue(msg.clone(), 12));
        assert_eq!(queue.pending_len(), 0);

        // Fail attempt 1 -> requeued for attempt 2; duplicate failure of attempt 1 ignored.
        queue.mark_failed(attempt1, "transient".to_string(), 13);
        assert_eq!(queue.pending_len(), 1);
        queue.mark_failed(attempt1_clone.clone(), "stale duplicate".to_string(), 14);
        assert_eq!(queue.pending_len(), 1);

        // Attempt 2 dequeued: stale mark_processed / mark_failed from attempt 1 ignored.
        let attempt2 = queue.dequeue_for_processing(15).unwrap();
        assert_eq!(attempt2.attempts, 2);
        queue.mark_processed(attempt1_clone.clone());
        assert!(!queue.is_processed(&id));
        queue.mark_failed(attempt1_clone, "stale".to_string(), 16);
        assert_eq!(queue.pending_len(), 0);

        // Duplicate completion and late failure after terminal success ignored.
        let attempt2_clone = attempt2.clone();
        queue.mark_processed(attempt2);
        assert!(queue.is_processed(&id));
        queue.mark_failed(attempt2_clone, "too late".to_string(), 17);
        assert_eq!(queue.pending_len(), 0);
        assert!(!queue.enqueue(msg, 18));
    }
}
