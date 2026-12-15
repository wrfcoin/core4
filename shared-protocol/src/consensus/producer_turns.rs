//! Producer turn order (`producer_turn_order_v1`).
//!
//! Before this feature any seated producer may sign any height, and the only
//! timing rules are the parent / median-time-past floors and the local
//! future-drift cap, so one producer can take every block and run the
//! height-based clocks (epochs, reveal windows, activation heights) fast.
//!
//! From its activation a block at height `h` is valid only when its producer's
//! turn has come:
//!
//! - **Roster.** The producer set in force at `h` (the same set the authority
//!   gate resolves), in `producer_id` order. That is the order `state_root`
//!   commits members in (`ProducerSetChange::canonical_members`); the order a
//!   change happened to list them in is not committed, so it cannot decide
//!   turns. For the chain-888 genesis set this is `mango-mini`, `n5-node-a`,
//!   `producer-standby`: `h mod 3 == 0` is `mango-mini`'s turn. An off-chain
//!   rotation heartbeat must use the same order to agree with this rule. A
//!   seated outsider takes its `producer_id`'s sorted place and N grows by
//!   one; every member keeps one primary turn per round.
//! - **Primary.** The member at index `h mod N` has rank 0; the member after it
//!   in roster order has rank 1, and so on around the roster.
//! - **Spacing and fallback.** A block by the rank-`r` member must carry a
//!   timestamp at least [`TURN_MIN_SPACING_SECS`] + `r` ×
//!   [`TURN_FALLBACK_STEP_SECS`] after its parent's, compared at the signed
//!   header's millisecond precision (never seconds floored separately). The primary produces on
//!   cadence; when it is offline the next member may step in one step later,
//!   and so on, so one absent producer costs one fallback step per turn and
//!   never halts the chain.
//!
//! Only header timestamps are read (the block's and its parent's), never a
//! node's own clock, so every node reaches the same verdict. Because every
//! block must be at least the spacing after its parent, and the existing
//! future-drift cap bounds how far ahead of real time a timestamp may be, no
//! producer can make blocks faster than one per spacing interval.
//!
//! Each member gets one primary turn per round, so a seat's share of turns is
//! its share of seats: the `producer_set_change_v1` rule that outsiders hold
//! under one third of the seats is what keeps them under one third of turns.
//! There is no penalty for a missed turn beyond the lost reward (owner rule:
//! no downtime slashing; the owner removes a seat after a week offline).

use crate::blockchain::block::Block;
use crate::consensus::producer_authority::resolve_authorized_producers_at;
use crate::consensus::producer_set::{ProducerMember, ProducerSetChange};
use crate::crypto::chain_binding::{ConsensusFeature, feature_active};

/// Minimum time between a block and its parent, for the primary (seconds).
/// Below the chain's ~77 s heartbeat, so an on-cadence primary is never late.
pub const TURN_MIN_SPACING_SECS: i64 = 60;

/// Extra wait per fallback rank (seconds), as in the off-chain rotation design.
pub const TURN_FALLBACK_STEP_SECS: i64 = 60;

/// Whether `producer_turn_order_v1` is in force at `height`.
pub fn producer_turn_order_v1_active(height: u64) -> bool {
    feature_active(ConsensusFeature::ProducerTurnOrderV1, height)
}

/// `members` in roster order (`producer_id`; ids are unique in a valid set).
pub fn turn_roster(members: &[ProducerMember]) -> Vec<&ProducerMember> {
    let mut roster: Vec<&ProducerMember> = members.iter().collect();
    roster.sort_by(|a, b| a.producer_id.cmp(&b.producer_id));
    roster
}

/// The rank of the member holding `key` at `height`: 0 for the primary, then
/// 1, 2, ... around the roster. `None` when no member holds `key`.
pub fn turn_rank(members: &[ProducerMember], height: u64, key: &[u8; 32]) -> Option<u64> {
    let roster = turn_roster(members);
    let n = roster.len() as u64;
    if n == 0 {
        return None;
    }
    let index = roster.iter().position(|m| &m.public_key == key)? as u64;
    let primary = height % n;
    Some((index + n - primary) % n)
}

/// The earliest header timestamp, in milliseconds, a rank-`rank` block may
/// carry after a parent stamped at `parent_timestamp_millis`.
pub fn earliest_turn_timestamp_millis(parent_timestamp_millis: i64, rank: u64) -> i64 {
    let rank = i64::try_from(rank).unwrap_or(i64::MAX);
    parent_timestamp_millis
        .saturating_add(TURN_MIN_SPACING_SECS.saturating_mul(1_000))
        .saturating_add(rank.saturating_mul(TURN_FALLBACK_STEP_SECS).saturating_mul(1_000))
}

/// Why a block is out of turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnError {
    /// The producer set history does not validate.
    History(String),
    /// The parent block's timestamp is not available to check against.
    ParentUnknown,
    /// The block's producer key holds no seat at this height.
    NotAMember,
    /// The block is earlier than its producer's turn allows (milliseconds).
    TooEarly { rank: u64, earliest_millis: i64, timestamp_millis: i64 },
}

impl std::fmt::Display for TurnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::History(e) => write!(f, "SP_CONS_TURN_HISTORY: {e}"),
            Self::ParentUnknown => write!(f, "SP_CONS_TURN_PARENT_UNKNOWN"),
            Self::NotAMember => write!(f, "SP_CONS_TURN_NOT_A_MEMBER"),
            Self::TooEarly { rank, earliest_millis, timestamp_millis } => write!(
                f,
                "SP_CONS_NOT_YOUR_TURN: rank {rank} may produce from timestamp {earliest_millis} ms, block has {timestamp_millis} ms"
            ),
        }
    }
}

/// The turn rule for `block`, given the producer-set history the authority
/// gate uses (the PRE-block state's) and the parent's header timestamp in
/// milliseconds (`timestamp_millis()`, the precision the header is signed at).
///
/// `Ok` when the feature is not in force at the block's height, or on a chain
/// that never seeded a producer set (the authority gate's own exemption).
/// Run it after the authority gate, which authenticates `producer_pubkey`.
pub fn check_producer_turn(
    block: &Block,
    history: &[ProducerSetChange],
    parent_timestamp_millis: Option<i64>,
) -> Result<(), TurnError> {
    if !producer_turn_order_v1_active(block.height) || history.is_empty() {
        return Ok(());
    }
    let members = resolve_authorized_producers_at(history, block.height).map_err(TurnError::History)?;
    let rank = turn_rank(&members, block.height, &block.producer_pubkey).ok_or(TurnError::NotAMember)?;
    let parent = parent_timestamp_millis.ok_or(TurnError::ParentUnknown)?;
    let earliest_millis = earliest_turn_timestamp_millis(parent, rank);
    let timestamp_millis = block.timestamp.timestamp_millis();
    if timestamp_millis < earliest_millis {
        return Err(TurnError::TooEarly { rank, earliest_millis, timestamp_millis });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, k: u8) -> ProducerMember {
        ProducerMember { producer_id: id.into(), payout_address: String::new(), public_key: [k; 32] }
    }

    #[test]
    fn ranks_rotate_round_robin_in_producer_id_order() {
        // Given out of order: the roster sorts by id (a, b, c).
        let set = vec![m("c", 3), m("a", 1), m("b", 2)];
        // h = 3: 3 mod 3 = 0 -> a primary.
        assert_eq!(turn_rank(&set, 3, &[1; 32]), Some(0));
        assert_eq!(turn_rank(&set, 3, &[2; 32]), Some(1));
        assert_eq!(turn_rank(&set, 3, &[3; 32]), Some(2));
        // h = 4 -> b primary, c next, a last.
        assert_eq!(turn_rank(&set, 4, &[2; 32]), Some(0));
        assert_eq!(turn_rank(&set, 4, &[3; 32]), Some(1));
        assert_eq!(turn_rank(&set, 4, &[1; 32]), Some(2));
        assert_eq!(turn_rank(&set, 4, &[9; 32]), None);
        assert_eq!(turn_rank(&[], 4, &[1; 32]), None);
        // Every height has exactly one primary, and each member is primary
        // once per round.
        for round in 0..5u64 {
            let mut primaries: Vec<u8> = (round * 3..round * 3 + 3)
                .map(|h| [1u8, 2, 3].into_iter().find(|k| turn_rank(&set, h, &[*k; 32]) == Some(0)).unwrap())
                .collect();
            primaries.sort();
            assert_eq!(primaries, vec![1, 2, 3]);
        }
    }

    #[test]
    fn earliest_timestamp_is_spacing_plus_rank_steps_in_millis_and_saturates() {
        assert_eq!(earliest_turn_timestamp_millis(1_000, 0), 1_000 + TURN_MIN_SPACING_SECS * 1_000);
        assert_eq!(
            earliest_turn_timestamp_millis(1_000, 2),
            1_000 + (TURN_MIN_SPACING_SECS + 2 * TURN_FALLBACK_STEP_SECS) * 1_000
        );
        assert_eq!(earliest_turn_timestamp_millis(i64::MAX - 1, 5), i64::MAX);
        assert_eq!(earliest_turn_timestamp_millis(0, u64::MAX), i64::MAX);
    }
}
