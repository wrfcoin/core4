//! Bootstrap-peer auto-redial state machine (#1668).
//!
//! After a peer disconnect (e.g. the operator restarts the remote container)
//! libp2p does not, on its own, redial entries listed in
//! `WRFCOIN_P2P_BOOTSTRAP`. This module owns both the initial and periodic
//! dial state per
//! bootstrap entry: it tracks whether each configured peer is currently
//! connected, and when to attempt the next redial.
//!
//! The backoff is jittered exponential, base = `interval`, multiplier 2x,
//! capped at `max_backoff`. Jitter is a random 0..25% bonus applied on top
//! of the bounded delay to avoid synchronised dial storms when multiple
//! peers come back at once.

use std::time::{Duration, Instant};

use libp2p::{Multiaddr, PeerId};

/// A stale connection can close just after the first post-suspend tick.
/// Remember one wake for up to six normal redial ticks. Never bypass dial
/// admission, reset peer health or interrupt a pending dial.
#[derive(Default)]
pub(crate) struct WakeRetry {
    since: Option<Instant>,
}

impl WakeRetry {
    pub(crate) fn tick(
        &mut self,
        peers: &mut [BootstrapPeerRedial],
        offline: bool,
        elapsed: Duration,
        now: Instant,
    ) {
        if elapsed >= Duration::from_secs(120) {
            self.since = Some(now);
        }
        let Some(start) = self.since else { return };
        if now.saturating_duration_since(start) > Duration::from_secs(30) {
            self.since = None;
            return;
        }
        if !offline {
            return;
        }
        self.since = None;
        if let Some(peer) = peers
            .iter_mut()
            .filter(|peer| peer.pending_dial.is_none())
            .min_by_key(|peer| peer.next_attempt)
        {
            peer.next_attempt = peer.next_attempt.min(now);
        }
    }
}

/// Per-bootstrap-peer redial state.
#[derive(Debug)]
pub(crate) struct BootstrapPeerRedial {
    /// Full multiaddr (including `/p2p/<peer_id>` if present).
    pub addr: Multiaddr,
    /// Extracted peer id from the multiaddr, if available. Required for
    /// "is this peer currently connected?" checks. Entries without a peer
    /// id fall back to "dial unconditionally on a fixed cadence" since we
    /// can't observe the connection state.
    pub peer_id: Option<PeerId>,
    /// Earliest time we may attempt the next dial. Initialised by the caller;
    /// startup uses zero delay so its first dial reaches the same policy gate
    /// as every retry.
    pub next_attempt: Instant,
    /// Only a failure of this specific dial can extend the backoff.
    pub pending_dial: Option<libp2p::swarm::ConnectionId>,
    /// Number of consecutive failed redials. Reset to 0 on
    /// `ConnectionEstablished`.
    pub consecutive_failures: u32,
}

impl BootstrapPeerRedial {
    pub fn new(addr: Multiaddr, peer_id: Option<PeerId>, now: Instant, initial_delay: Duration) -> Self {
        Self {
            addr,
            peer_id,
            next_attempt: now + initial_delay,
            pending_dial: None,
            consecutive_failures: 0,
        }
    }

    pub fn owns_failure(&self, id: libp2p::swarm::ConnectionId) -> bool {
        self.pending_dial == Some(id)
    }

    pub fn mark_connected(&mut self) {
        self.pending_dial = None;
        self.consecutive_failures = 0;
    }

    pub fn schedule_after_disconnect(&mut self, now: Instant, base_interval: Duration) {
        self.mark_connected();
        self.next_attempt = now + base_interval;
    }

    pub fn schedule_after_failure(
        &mut self,
        now: Instant,
        base_interval: Duration,
        max_backoff: Duration,
    ) {
        self.pending_dial = None;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay = compute_backoff(self.consecutive_failures, base_interval, max_backoff);
        self.next_attempt = now + delay;
    }
}

/// Compute the jittered exponential backoff for the next redial attempt.
///
/// `failures = 0` returns the base interval (no extra delay). Each
/// additional failure doubles the delay up to `max_backoff`. A random
/// 0..25% jitter is added on top of the bounded value to spread out dial
/// attempts across a cluster of failing peers.
pub(crate) fn compute_backoff(
    failures: u32,
    base: Duration,
    max_backoff: Duration,
) -> Duration {
    // Cap the exponent so 2^n doesn't overflow. 2^20 * 30s = ~365 days,
    // far past max_backoff for any sane config.
    let exp = 2u64.saturating_pow(failures.min(20));
    let base_secs = base.as_secs_f64();
    let raw_secs = base_secs * (exp as f64);
    let bounded = Duration::from_secs_f64(raw_secs.min(max_backoff.as_secs_f64()));
    let jitter_max_ms = bounded.as_millis() as u64 / 4;
    let jitter_ms = if jitter_max_ms == 0 {
        0
    } else {
        use rand::Rng;
        rand::thread_rng().gen_range(0..=jitter_max_ms)
    };
    bounded + Duration::from_millis(jitter_ms)
}

/// Extract the `/p2p/<peer_id>` component from a multiaddr, if present.
pub(crate) fn peer_id_from_multiaddr(addr: &Multiaddr) -> Option<PeerId> {
    addr.iter().find_map(|p| match p {
        libp2p::multiaddr::Protocol::P2p(peer_id) => Some(peer_id),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_zero_failures_returns_base_with_jitter() {
        let base = Duration::from_secs(30);
        let max = Duration::from_secs(300);
        let backoff = compute_backoff(0, base, max);
        assert!(backoff >= base, "backoff {backoff:?} < base {base:?}");
        assert!(
            backoff <= base + base / 4,
            "backoff {backoff:?} exceeded base + 25% jitter"
        );
    }

    #[test]
    fn backoff_doubles_until_cap() {
        let base = Duration::from_secs(10);
        let cap = Duration::from_secs(80);

        // failures=0 -> 10s
        // failures=1 -> 20s
        // failures=2 -> 40s
        // failures=3 -> 80s (cap)
        // failures=10 -> 80s (cap)
        for n in 3..=10 {
            let backoff = compute_backoff(n, base, cap);
            assert!(
                backoff >= cap && backoff <= cap + cap / 4,
                "failures={n}: backoff {backoff:?} not within [cap, cap+25%]"
            );
        }
    }

    #[test]
    fn backoff_respects_max_cap_for_extreme_values() {
        let backoff =
            compute_backoff(u32::MAX, Duration::from_secs(30), Duration::from_secs(300));
        assert!(
            backoff <= Duration::from_secs(300) + Duration::from_secs(75),
            "extreme failure count produced runaway backoff: {backoff:?}"
        );
    }

    #[test]
    fn compute_backoff_bounded_at_u32_max_and_adjacent() {
        let base = Duration::from_secs(15);
        let cap = Duration::from_secs(120);
        for failures in [u32::MAX - 1, u32::MAX] {
            let got = compute_backoff(failures, base, cap);
            assert!(got >= cap, "failures={failures}: {got:?} < {cap:?}");
            assert!(got <= cap + cap / 4, "failures={failures}: {got:?} > max+25%");
        }
    }

    #[test]
    fn peer_id_from_multiaddr_extracts_p2p_component() {
        let peer_id = PeerId::random();
        let addr: Multiaddr =
            format!("/ip4/127.0.0.1/tcp/8555/p2p/{peer_id}").parse().unwrap();
        assert_eq!(peer_id_from_multiaddr(&addr), Some(peer_id));
    }

    #[test]
    fn peer_id_from_multiaddr_missing_returns_none() {
        let addr: Multiaddr = "/ip4/127.0.0.1/tcp/8555".parse().unwrap();
        assert_eq!(peer_id_from_multiaddr(&addr), None);
    }

    #[test]
    fn wake_makes_one_disconnected_seed_eligible_at_exact_boundary() {
        let now = Instant::now();
        let delay = Duration::from_secs(300);
        let mut seeds = [BootstrapPeerRedial::new(
            "/ip4/127.0.0.1/tcp/9000".parse().unwrap(), None, now, delay,
        )];
        WakeRetry::default().tick(&mut seeds, true, Duration::from_millis(119_999), now);
        assert_eq!(seeds[0].next_attempt, now + delay);
        WakeRetry::default().tick(&mut seeds, true, Duration::from_secs(120), now);
        assert_eq!(seeds[0].next_attempt, now, "retry is eligible at the wake boundary");
    }

    #[test]
    fn wake_retries_once_when_a_stale_connection_closes_after_resume() {
        let mut wake = WakeRetry::default();
        let start = Instant::now();
        let now = start + Duration::from_secs(5);
        let delay = Duration::from_secs(300);
        let mut seeds = [BootstrapPeerRedial::new(
            "/ip4/127.0.0.1/tcp/9000".parse().unwrap(), None, start, delay,
        )];
        wake.tick(&mut seeds, false, Duration::from_secs(120), start);
        assert_eq!(seeds[0].next_attempt, start + delay);
        seeds[0].schedule_after_disconnect(start + Duration::from_secs(1), delay);
        wake.tick(&mut seeds, true, Duration::from_secs(5), now);
        assert_eq!(seeds[0].next_attempt, now);
        seeds[0].schedule_after_failure(now, delay, delay);
        let later = seeds[0].next_attempt;
        wake.tick(&mut seeds, true, Duration::from_secs(5), now + Duration::from_secs(5));
        assert_eq!(seeds[0].next_attempt, later, "one acceleration per wake");
    }

    #[test]
    fn preview12_wake_with_paused_clock_retries_one_seed_only_when_offline() {
        let now = Instant::now();
        let delay = Duration::from_secs(300);
        let mut bootstrap_peers = [1, 2, 3].map(|port| {
            BootstrapPeerRedial::new(
                format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap(),
                None,
                now,
                delay,
            )
        });
        bootstrap_peers[0].pending_dial = Some(libp2p::swarm::ConnectionId::new_unchecked(1));
        bootstrap_peers[1].consecutive_failures = 4;
        let mut wake = WakeRetry::default();
        wake.tick(&mut bootstrap_peers, false, Duration::from_secs(3600), now);
        wake.tick(&mut bootstrap_peers, true, Duration::from_secs(5), now + Duration::from_secs(31));
        assert!(bootstrap_peers.iter().all(|bootstrap| bootstrap.next_attempt > now));
        WakeRetry::default().tick(&mut bootstrap_peers, true, Duration::from_secs(3600), now);
        assert_eq!(bootstrap_peers[1].next_attempt, now);
        assert_eq!(bootstrap_peers[1].consecutive_failures, 4);
        assert!(bootstrap_peers[0].next_attempt > now && bootstrap_peers[2].next_attempt > now);
    }

    #[test]
    fn preview12_unrelated_discovery_failures_do_not_postpone_seed_redial() {
        use libp2p::swarm::ConnectionId;
        let now = Instant::now();
        let mut state = BootstrapPeerRedial::new(
            "/ip4/127.0.0.1/tcp/9000".parse().unwrap(),
            None,
            now,
            Duration::ZERO,
        );
        let dial = ConnectionId::new_unchecked(1);
        state.pending_dial = Some(dial);
        assert!(!state.owns_failure(ConnectionId::new_unchecked(2)));
        assert!(state.owns_failure(dial));
        state.mark_connected();
        assert!(!state.owns_failure(dial));
        state.pending_dial = Some(dial);
        state.schedule_after_failure(now, Duration::from_secs(30), Duration::from_secs(300));
        assert!(!state.owns_failure(dial));
        assert_eq!(state.consecutive_failures, 1);
    }

    #[test]
    fn disconnect_resets_backoff_to_base_interval() {
        let now = Instant::now();
        let mut state = BootstrapPeerRedial::new(
            "/ip4/127.0.0.1/tcp/8555".parse().unwrap(),
            None,
            now,
            Duration::from_secs(300),
        );
        state.consecutive_failures = 7;

        state.schedule_after_disconnect(now, Duration::from_secs(30));

        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(state.next_attempt, now + Duration::from_secs(30));
    }

    #[test]
    fn async_failure_reschedules_from_incremented_failure_count() {
        let now = Instant::now();
        let mut state = BootstrapPeerRedial::new(
            "/ip4/127.0.0.1/tcp/8555".parse().unwrap(),
            None,
            now,
            Duration::from_secs(30),
        );

        state.schedule_after_failure(now, Duration::from_secs(30), Duration::from_secs(300));

        assert_eq!(state.consecutive_failures, 1);
        assert!(state.next_attempt >= now + Duration::from_secs(60));
        assert!(state.next_attempt <= now + Duration::from_secs(75));
    }

    #[test]
    fn obsolete_dial_failure_does_not_reschedule_connected_peer() {
        use libp2p::swarm::ConnectionId;
        let now = Instant::now();
        let mut state = BootstrapPeerRedial::new(
            Multiaddr::empty().with(libp2p::multiaddr::Protocol::Memory(1)),
            None,
            now,
            Duration::from_secs(30),
        );
        let stale_dial = ConnectionId::new_unchecked(42);
        state.pending_dial = Some(stale_dial);
        let scheduled_before = state.next_attempt;
        state.mark_connected();
        assert!(!state.owns_failure(stale_dial));
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(state.next_attempt, scheduled_before);
    }
}
