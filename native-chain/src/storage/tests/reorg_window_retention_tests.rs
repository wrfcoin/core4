//! A checkpoint write must leave every fork point inside the reorg window
//! rebuildable from durable storage (activation-crossing run, 2026-11-21).
//!
//! Before: each checkpoint kept only itself (plus the genesis anchor) and
//! deleted the whole write-ahead log below it. A reorg whose fork point sat
//! below the newest checkpoint then found only the genesis anchor and an empty
//! log, and silently rebuilt the fork point as genesis state.

use super::*;
use crate::blockchain::chain::MAX_REORG_DEPTH;

const REWARD: u128 = 10;

/// Persist blocks `from..=to`, one reward each, and record the canonical
/// state root after every block.
async fn extend(
    storage: &mut Storage,
    blockchain: &mut Blockchain,
    user: Address,
    from: u64,
    to: u64,
    roots: &mut BTreeMap<u64, String>,
) {
    for height in from..=to {
        let transition = StateTransition::ApplyReward {
            address: user,
            amount: Balance(REWARD),
            reason: "block".to_string(),
        };
        blockchain
            .apply_state_transition(transition.clone())
            .unwrap();
        let mut block = Block::new(3, blockchain.tip, vec![], 1, height);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        blockchain.add_block(block.clone()).unwrap();
        let checkpoint = storage
            .checkpoint_state_bytes(height, &blockchain.state)
            .unwrap();
        storage
            .persist_block(block, vec![transition], checkpoint)
            .await
            .unwrap();
        roots.insert(height, blockchain.state.state_root.to_string());
    }
}

fn user() -> Address {
    addr(0x5A)
}

fn balance_of(state: &State) -> Balance {
    state
        .get_account(&user())
        .map(|a| a.balance)
        .unwrap_or(Balance(0))
}

/// Every fork point in `tip - MAX_REORG_DEPTH ..= tip` has a checkpoint at or
/// below it and an unbroken log from that checkpoint up to it.
fn assert_window_covered(storage: &Storage, tip: u64, roots: &BTreeMap<u64, String>) {
    for fork in tip.saturating_sub(MAX_REORG_DEPTH)..=tip {
        let (cp, state) = storage
            .load_fork_point_base(fork)
            .unwrap_or_else(|e| panic!("fork {fork} (tip {tip}): {e}"))
            .unwrap_or_else(|| panic!("fork {fork} (tip {tip}): no checkpoint at or below"));
        assert!(cp <= fork);
        assert_eq!(
            balance_of(&state),
            Balance(u128::from(cp) * REWARD),
            "checkpoint {cp} content"
        );
        if cp > 0 {
            assert_eq!(
                &state.state_root.to_string(),
                &roots[&cp],
                "checkpoint {cp} root"
            );
        }
        let heights: Vec<u64> = storage
            .load_wal_transitions_range(cp + 1, fork)
            .unwrap()
            .into_iter()
            .map(|(h, _)| h)
            .collect();
        let expected: Vec<u64> = (cp + 1..=fork).collect();
        assert_eq!(
            heights, expected,
            "fork {fork} (tip {tip}): log gap above checkpoint {cp}"
        );
    }
}

#[tokio::test]
async fn every_fork_point_in_the_reorg_window_stays_rebuildable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.redb");
    let mut storage = Storage::open(&path, 25).unwrap();
    let mut blockchain = Blockchain::default();
    blockchain.state.create_account(user(), Balance(0));
    storage
        .persist_genesis_state(&blockchain.state)
        .await
        .unwrap();
    let mut roots = BTreeMap::new();

    // Grow past several checkpoints and check the window after each step,
    // including off-interval tips and a shutdown checkpoint mid-way.
    let mut tip = 0;
    for step in [24u64, 1, 50, 37, 13, 100, 75, 1] {
        extend(
            &mut storage,
            &mut blockchain,
            user(),
            tip + 1,
            tip + step,
            &mut roots,
        )
        .await;
        tip += step;
        assert_window_covered(&storage, tip, &roots);
        if step == 37 {
            storage
                .force_checkpoint(&blockchain.state, tip)
                .await
                .unwrap();
            assert_window_covered(&storage, tip, &roots);
        }
    }

    // The log stays bounded: nothing at or below the retained base survives.
    let base = {
        let read = storage.db.begin_read().unwrap();
        let checkpoints = read.open_table(CHECKPOINTS_TABLE).unwrap();
        let mut heights = Vec::new();
        for entry in checkpoints.iter().unwrap() {
            heights.push(entry.unwrap().0.value());
        }
        assert!(
            heights.contains(&GENESIS_ANCHOR_HEIGHT),
            "genesis anchor kept"
        );
        heights
            .into_iter()
            .find(|h| *h != GENESIS_ANCHOR_HEIGHT)
            .unwrap()
    };
    assert!(
        base <= tip - MAX_REORG_DEPTH && base + MAX_REORG_DEPTH + 25 >= tip,
        "base {base}"
    );
    assert!(
        storage
            .load_wal_transitions_range(0, base)
            .unwrap()
            .is_empty()
    );

    // A restart reads the same tip state as before the change.
    drop(storage);
    let storage = Storage::open(&path, 25).unwrap();
    let reloaded = storage.load_state().unwrap().unwrap();
    assert_eq!(reloaded.height, tip);
    assert_eq!(reloaded.state.state_root.to_string(), roots[&tip]);
    assert_eq!(
        balance_of(&reloaded.state),
        Balance(u128::from(tip) * REWARD)
    );
}

/// The run's exact shape: a shutdown checkpoint at a side tip two blocks above
/// the fork point, on a chain whose only other checkpoint is the genesis anchor.
#[tokio::test]
async fn a_shutdown_checkpoint_above_the_fork_keeps_the_fork_point() {
    let dir = tempfile::tempdir().unwrap();
    let mut storage = Storage::open(&dir.path().join("chain.redb"), 100).unwrap();
    let mut blockchain = Blockchain::default();
    blockchain.state.create_account(user(), Balance(0));
    storage
        .persist_genesis_state(&blockchain.state)
        .await
        .unwrap();
    let mut roots = BTreeMap::new();
    extend(&mut storage, &mut blockchain, user(), 1, 58, &mut roots).await;
    storage
        .force_checkpoint(&blockchain.state, 58)
        .await
        .unwrap();
    assert_window_covered(&storage, 58, &roots);
    let (cp, _) = storage.load_fork_point_base(56).unwrap().unwrap();
    assert_eq!(
        cp, GENESIS_ANCHOR_HEIGHT,
        "only the anchor is at or below 56"
    );
}

/// A log that no longer reaches the fork point is a named refusal, not the
/// genesis anchor with an empty log.
#[tokio::test]
async fn a_fork_point_below_the_retained_log_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut storage = Storage::open(&dir.path().join("chain.redb"), 100).unwrap();
    let mut blockchain = Blockchain::default();
    blockchain.state.create_account(user(), Balance(0));
    storage
        .persist_genesis_state(&blockchain.state)
        .await
        .unwrap();
    let mut roots = BTreeMap::new();
    extend(&mut storage, &mut blockchain, user(), 1, 58, &mut roots).await;
    storage
        .force_checkpoint(&blockchain.state, 58)
        .await
        .unwrap();
    // The layout an older binary leaves behind: the log below 58 is gone.
    // An older binary also never writes `META_WAL_COMPLETE_ABOVE`.
    {
        let txn = storage.db.begin_write().unwrap();
        txn.open_table(WAL_TABLE)
            .unwrap()
            .retain(|_, _| false)
            .unwrap();
        txn.open_table(META_TABLE)
            .unwrap()
            .remove(META_WAL_COMPLETE_ABOVE)
            .unwrap();
        txn.commit().unwrap();
    }
    match storage.load_fork_point_base(56) {
        Err(StorageError::ForkPointNotCovered {
            fork_height,
            checkpoint_height,
            covered_from,
        }) => {
            assert_eq!((fork_height, checkpoint_height, covered_from), (56, 0, 58));
        },
        other => panic!(
            "expected ForkPointNotCovered, got {:?}",
            other.map(|o| o.map(|p| p.0))
        ),
    }
    // At or above the retained checkpoint the base is still usable.
    assert_eq!(storage.load_fork_point_base(58).unwrap().unwrap().0, 58);
    // Restart is unaffected.
    let reloaded = storage.load_state().unwrap().unwrap();
    assert_eq!(reloaded.state.state_root.to_string(), roots[&58]);
}
