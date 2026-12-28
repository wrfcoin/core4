//! Shared, cheaply-cloneable snapshot of per-peer sync status (#2820).
//!
//! The `SyncManager` lives inside the node event loop and cannot be borrowed
//! by the API layer, so the loop publishes a serializable snapshot here on the
//! same tick that already publishes the aggregate sync observation, and the
//! launch_api route reads it lock-free of the loop. Mirrors the
//! [`crate::discovered::DiscoveredPeers`] pattern (#1407).

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// One peer's rotation-relevant sync state, flattened to plain data so the
/// API layer needs no access to `SyncManager` internals or `Instant`s.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SyncPeerSurfaceEntry {
    pub peer_id: String,
    pub advertised_height: u64,
    /// Height a peer must advertise to serve the next needed range.
    pub required_height: u64,
    /// Seconds since the advertised height was last refreshed; `None` when
    /// the entry predates timestamping.
    pub advertisement_age_secs: Option<u64>,
    /// Seconds since the peer's current connection was established.
    pub connection_age_secs: Option<u64>,
    pub in_flight_requests: u32,
    pub consecutive_transport_failures: u32,
    pub cooling_down: bool,
    pub retry_after_ms: u64,
    pub banned: bool,
    pub metered: bool,
    pub priority: i64,
    pub eligible: bool,
    /// How the peer qualifies when eligible: `strict` (normal height gate) or
    /// `fallback_probe` (qualifies only through the bounded stale-alternate
    /// probe, #2818, armed by a failure of the next needed range).
    pub eligible_via: Option<&'static str>,
    /// First disqualifier in selection-filter order: `banned` |
    /// `busy_in_flight` | `cooldown` | `failed_this_range` |
    /// `stale_advertisement`.
    pub ineligible_reason: Option<&'static str>,
}

/// Shared handle carried on `P2pHandle` / `P2pClient`.
#[derive(Debug, Clone, Default)]
pub struct SyncPeersSurface {
    inner: Arc<RwLock<Vec<SyncPeerSurfaceEntry>>>,
    bootstrap_retry: Arc<RwLock<Option<std::time::Instant>>>,
    recovery_height: Arc<RwLock<Option<(u64, Instant)>>>,
}

impl SyncPeersSurface {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the snapshot wholesale. Called from the node loop's sync tick;
    /// a poisoned lock is treated as an empty publish rather than a panic in
    /// the event loop.
    pub fn publish(&self, entries: Vec<SyncPeerSurfaceEntry>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = entries;
        }
    }

    pub(crate) fn set_recovery_height(&self, height: u64, now: Instant) {
        if let Ok(mut slot) = self.recovery_height.write() {
            *slot = Some((height, now));
        }
    }

    /// Published every 250 ms. A stopped publisher cannot keep a watch
    /// eligible using an old sample. None means the network loop is silent,
    /// while Some(0) means it is alive with no recent peer advertisement.
    pub fn recovery_height(&self, now: Instant) -> Option<u64> {
        self.recovery_height
            .read()
            .ok()
            .and_then(|slot| *slot)
            .filter(|(_, at)| now.saturating_duration_since(*at) < Duration::from_secs(5))
            .map(|(height, _)| height)
    }

    pub(crate) fn set_bootstrap_retry(&self, deadline: Option<std::time::Instant>) {
        if let Ok(mut guard) = self.bootstrap_retry.write() {
            *guard = deadline;
        }
    }

    /// Earliest planned bootstrap retry. No peer identity or address is exposed.
    pub fn bootstrap_retry_secs(&self) -> Option<u64> {
        self.bootstrap_retry.read().ok()?.map(|deadline| {
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_secs()
        })
    }

    /// Aggregate only. The per-peer breakdown remains on the reader route.
    pub fn stale_advertisements(&self) -> usize {
        self.inner.read().map_or(0, |entries| {
            entries
                .iter()
                .filter(|entry| entry.advertisement_age_secs.is_some_and(|age| age >= 300))
                .count()
        })
    }

    /// Current snapshot (clone-out; the vector is bounded by connected-peer
    /// count).
    pub fn snapshot(&self) -> Vec<SyncPeerSurfaceEntry> {
        self.inner
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod sync_surface_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn recovery_height_does_not_outlive_the_publisher() {
        let surface = SyncPeersSurface::new();
        let now = Instant::now();
        assert_eq!(surface.recovery_height(now), None);
        surface.set_recovery_height(0, now);
        assert_eq!(surface.recovery_height(now), Some(0));
        surface.set_recovery_height(108, now);
        assert_eq!(surface.recovery_height(now), Some(108));
        assert_eq!(surface.recovery_height(now + Duration::from_secs(5)), None);
        surface.set_recovery_height(100, now);
        assert_eq!(surface.recovery_height(now), Some(100));
    }

    fn synth_entry(label: &str, age: Option<u64>) -> SyncPeerSurfaceEntry {
        SyncPeerSurfaceEntry {
            peer_id: label.to_string(),
            advertised_height: 100,
            required_height: 99,
            advertisement_age_secs: age,
            connection_age_secs: Some(10),
            in_flight_requests: 0,
            consecutive_transport_failures: 0,
            cooling_down: false,
            retry_after_ms: 0,
            banned: false,
            metered: false,
            priority: 0,
            eligible: true,
            eligible_via: Some("strict"),
            ineligible_reason: None,
        }
    }

    #[test]
    fn publish_replaces_snapshot_and_caller_copy_cannot_mutate_state() {
        let surface = SyncPeersSurface::new();
        surface.publish(vec![synth_entry("p-a", Some(10)), synth_entry("p-b", Some(20))]);
        let mut copy = surface.snapshot();
        assert_eq!(copy.len(), 2);
        copy[0].peer_id = "mutated-local".to_string();
        copy.clear();
        assert_eq!(
            surface.snapshot().iter().map(|e| e.peer_id.as_str()).collect::<Vec<_>>(),
            vec!["p-a", "p-b"]
        );

        surface.publish(vec![synth_entry("p-c", Some(5))]);
        assert_eq!(
            surface.snapshot().iter().map(|e| e.peer_id.as_str()).collect::<Vec<_>>(),
            vec!["p-c"]
        );
    }

    #[test]
    fn stale_advertisements_handles_missing_and_300s_boundary() {
        let surface = SyncPeersSurface::new();
        surface.publish(vec![
            synth_entry("none", None),
            synth_entry("just-under", Some(299)),
            synth_entry("exact", Some(300)),
            synth_entry("beyond", Some(301)),
        ]);
        assert_eq!(surface.stale_advertisements(), 2);
        for (age, expected) in [(None, 0), (Some(299), 0), (Some(300), 1), (Some(301), 1)] {
            surface.publish(vec![synth_entry("sample", age)]);
            assert_eq!(surface.stale_advertisements(), expected, "age {age:?}");
        }
    }

    #[test]
    fn bootstrap_retry_clears_and_never_underflows_past_deadline() {
        let surface = SyncPeersSurface::new();
        assert_eq!(surface.bootstrap_retry_secs(), None);
        surface.set_bootstrap_retry(Some(Instant::now() + Duration::from_secs(30)));
        assert!(surface.bootstrap_retry_secs().is_some());
        surface.set_bootstrap_retry(Some(Instant::now() - Duration::from_secs(5)));
        assert_eq!(surface.bootstrap_retry_secs(), Some(0));
        surface.set_bootstrap_retry(None);
        assert_eq!(surface.bootstrap_retry_secs(), None);
    }
}
