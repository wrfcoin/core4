use super::*;

fn policy() -> Policy {
    Policy {
        genesis: [1; 32],
        rules: [2; 32],
        heartbeat_seconds: 77,
        forecast_bps: 500,
        controller_limit_bps: 6_000,
        denominator: Denominator::Capacity,
    }
}

fn pair(p: &Policy) -> (Seal, Close) {
    let scope = p.scope().unwrap();
    let intents: Vec<_> = [Product::Station, Product::Airports]
        .into_iter()
        .enumerate()
        .map(|(i, product)| {
            let n = i as u8;
            Intent {
                id: [10 + n; 32],
                product,
                round: [20 + n; 32],
                owner: [30 + n; 32],
                controller: [40 + n; 32],
                payee: [50 + n; 20],
                prediction: [60 + n; 32],
                cutoff: 150,
                target: 200,
            }
        })
        .collect();
    let grades = intents
        .iter()
        .enumerate()
        .map(|(i, intent)| Grade {
            intent: intent.id,
            result: [70 + i as u8; 32],
            truth: [80 + i as u8; 32],
            controller: intent.controller,
            payee: intent.payee,
            observed: 2200,
            graded: 2300,
            decision: Decision::Award(1_000_000),
        })
        .collect();
    let batch = [90; 32];
    (
        Seal {
            scope,
            batch,
            at: 100,
            intents,
        },
        Close {
            scope,
            batch,
            at: 2400,
            height: 50_001,
            parent: [91; 32],
            control_evidence: [92; 32],
            fresh: MAX_SUPPLY,
            recycled: 0,
            contribution_spent: 10_000_000,
            grades,
        },
    )
}

#[test]
fn durable_award_refuses_same_intent_with_another_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trial");
    let p = policy();
    let (seal, mut close) = pair(&p);
    let mut journal = Journal::create(&path, p).unwrap();
    journal.append(Event::Seal(seal.clone())).unwrap();
    let before = journal.anchor();
    let receipt = journal.append(Event::Close(close.clone())).unwrap();
    let after = journal.anchor();
    drop(journal);
    assert!(Journal::open(&path, p, before).is_err());
    let mut reopened = Journal::open(&path, p, after).unwrap();
    close.grades[0].result = [99; 32];
    close.height += 1;
    assert!(reopened.append(Event::Close(close)).is_err());
    let mut reissued = seal;
    reissued.batch = [93; 32];
    reissued.at = 2500;
    for intent in &mut reissued.intents {
        intent.cutoff += 3000;
        intent.target += 3000;
        intent.round = [101; 32];
    }
    assert!(reopened.append(Event::Seal(reissued)).is_err());
    assert_eq!(reopened.anchor(), after);
    assert_eq!(receipt.projected_units, 2_000_000);
    assert_eq!(receipt.by_payee[&[50; 20]], 1_000_000);
}

#[test]
fn replay_is_independent_of_input_order() {
    let p = policy();
    let (mut seal, mut close) = pair(&p);
    let mut a = Review::new(p).unwrap();
    let mut b = Review::new(p).unwrap();
    a.apply(Event::Seal(seal.clone())).unwrap();
    seal.intents.reverse();
    b.apply(Event::Seal(seal)).unwrap();
    let result = a.apply(Event::Close(close.clone())).unwrap();
    close.grades.reverse();
    assert_eq!(result, b.apply(Event::Close(close)).unwrap());
    assert_eq!(a.anchor(), b.anchor());
}

#[test]
fn loss_and_result_ids_survive_reopen_and_cannot_be_relabelled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("loss");
    let p = policy();
    let (seal, mut close) = pair(&p);
    let mut journal = Journal::create(&path, p).unwrap();
    journal.append(Event::Seal(seal.clone())).unwrap();
    let win = close.clone();
    for g in &mut close.grades {
        g.decision = Decision::NoAward;
    }
    let loss = journal.append(Event::Close(close)).unwrap();
    assert_eq!(loss.projected_units, 0);
    assert!(loss.by_payee.is_empty());
    drop(journal);
    let mut restored = Journal::open(&path, p, loss.anchor).unwrap();
    let mut changed = win.clone();
    changed.height += 1;
    assert!(restored.append(Event::Close(changed)).is_err());

    let mut next = seal;
    next.at += 3000;
    next.batch = [100; 32];
    for (idx, intent) in next.intents.iter_mut().enumerate() {
        intent.id = [110 + idx as u8; 32];
        intent.cutoff += 3000;
        intent.target += 3000;
    }
    // Changing both IDs and clocks cannot reopen a lost round. Replaying
    // the journal must have restored both the owner and round indexes.
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        restored
            .append(Event::Seal(next.clone()))
            .unwrap_err()
            .to_string(),
        "inconsistent round timing"
    );
    assert_eq!(restored.anchor(), loss.anchor);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    for (idx, intent) in next.intents.iter_mut().enumerate() {
        intent.round = [130 + idx as u8; 32];
    }
    let mut repeat = win;
    repeat.at += 3000;
    repeat.height += 1;
    repeat.batch = next.batch;
    for (g, i) in repeat.grades.iter_mut().zip(&next.intents) {
        g.intent = i.id;
        g.observed += 3000;
        g.graded += 3000;
    }
    let sealed = restored.append(Event::Seal(next)).unwrap().anchor;
    assert_eq!(
        restored
            .append(Event::Close(repeat.clone()))
            .unwrap_err()
            .to_string(),
        "reused result"
    );
    assert_eq!(restored.anchor(), sealed);
    for (idx, g) in repeat.grades.iter_mut().enumerate() {
        g.result = [120 + idx as u8; 32];
    }
    assert_eq!(
        restored
            .append(Event::Close(repeat))
            .unwrap()
            .projected_units,
        2_000_000
    );
}

fn assert_writer_excluded(path: &std::path::Path, policy: Policy, anchor: Anchor) {
    let error = Journal::open(path, policy, anchor)
        .err()
        .expect("second writer admitted");
    assert!(
        matches!(
            error.downcast_ref::<std::fs::TryLockError>(),
            Some(std::fs::TryLockError::WouldBlock)
        ),
        "unexpected second writer error: {error:#}"
    );
}

#[cfg(unix)]
#[test]
fn journal_lock_control_duplicate_retains_lock() {
    use std::fs::{File, TryLockError};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control");
    let owner = File::create_new(&path).unwrap();
    owner.try_lock().unwrap();
    let duplicate = owner.try_clone().unwrap();
    drop(owner);
    let contender = File::options().read(true).write(true).open(&path).unwrap();
    assert!(matches!(
        contender.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    duplicate.unlock().unwrap();
    contender.try_lock().unwrap();
}

#[cfg(unix)]
#[test]
fn journal_lock_released_while_duplicate_survives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grade");
    let p = policy();
    let (seal, close) = pair(&p);
    let mut log = Journal::create(&path, p).unwrap();
    let anchor = log.append(Event::Seal(seal)).unwrap().anchor;
    let bytes = std::fs::read(&path).unwrap();
    // Same open file description as a pre-exec child, without a timing race.
    let inherited = log.duplicate_for_test().unwrap();
    assert_writer_excluded(&path, p, anchor);
    drop(log);
    let reopened = Journal::open(&path, p, anchor).unwrap();
    assert_eq!(reopened.anchor(), anchor);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    drop(inherited);
    let second = reopened.duplicate_for_test().unwrap();
    assert_writer_excluded(&path, p, anchor);
    drop(reopened);
    let mut replay = Journal::open(&path, p, anchor).unwrap();
    drop(second);
    assert_writer_excluded(&path, p, anchor);
    let receipt = replay.append(Event::Close(close)).unwrap();
    assert_eq!(receipt.projected_units, 2_000_000);
    drop(replay);
    let restored = Journal::open(&path, p, receipt.anchor).unwrap();
    assert_eq!(restored.anchor(), receipt.anchor);
}

#[test]
fn rejected_last_grade_does_not_consume_the_batch_or_modify_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("grade");
    let p = policy();
    let (seal, close) = pair(&p);
    let mut log = Journal::create(&path, p).unwrap();
    let anchor = log.append(Event::Seal(seal)).unwrap().anchor;
    let bytes = std::fs::read(&path).unwrap();
    let mutations: [fn(&mut Close); 13] = [
        |b| b.scope = [9; 32],
        |b| b.control_evidence = [0; 32],
        |b| b.grades[1].observed = 199,
        |b| b.grades[1].graded = b.at + 1,
        |b| b.grades[1].decision = Decision::Disputed,
        |b| b.grades[1].truth = [0; 32],
        |b| b.grades[1].payee = [6; 20],
        |b| b.grades[1].controller = [7; 32],
        |b| b.grades[1].decision = Decision::Award(u128::MAX),
        |b| b.grades[1].result = b.grades[0].result,
        |b| b.grades[1].intent = b.grades[0].intent,
        |b| b.grades[1].result = b.grades[0].intent,
        |b| {
            b.grades.pop();
        },
    ];
    for mutate in mutations {
        let mut bad = close.clone();
        mutate(&mut bad);
        assert!(log.append(Event::Close(bad)).is_err());
        assert_eq!(log.anchor(), anchor);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    drop(log);
    let mut reopened = Journal::open(&path, p, anchor).unwrap();
    assert_eq!(
        reopened
            .append(Event::Close(close))
            .unwrap()
            .projected_units,
        2_000_000
    );
}

#[test]
fn opportunity_guard_is_independent_of_submission_label() {
    let p = policy();
    let (seal, _) = pair(&p);
    let mut engine = Review::new(p).unwrap();
    let mut late = seal.clone();
    late.at = late.intents[0].cutoff;
    assert!(engine.apply(Event::Seal(late)).is_err());
    let before = engine.apply(Event::Seal(seal.clone())).unwrap().anchor;
    let mut changed = seal;
    changed.batch = [111; 32];
    for (idx, i) in changed.intents.iter_mut().enumerate() {
        i.id = [115 + idx as u8; 32];
        i.prediction = [120 + idx as u8; 32];
    }
    assert_eq!(
        engine.apply(Event::Seal(changed)).unwrap_err().to_string(),
        "repeated opportunity"
    );
    assert_eq!(engine.anchor(), before);
}

#[test]
fn both_products_share_one_controller_limit() {
    for denominator in [Denominator::Capacity, Denominator::Distributed] {
        let p = Policy {
            denominator,
            ..policy()
        };
        let (mut seal, mut close) = pair(&p);
        let mut engine = Review::new(p).unwrap();
        seal.intents[1].controller = seal.intents[0].controller;
        close.grades[1].controller = close.grades[0].controller;
        engine.apply(Event::Seal(seal)).unwrap();
        let result = engine.apply(Event::Close(close.clone()));
        if denominator == Denominator::Distributed {
            assert_eq!(result.unwrap_err().to_string(), "controller limit exceeded");
        } else {
            assert_eq!(result.unwrap().forecast_envelope, 21_388_888);
        }
    }
}

#[test]
fn tiny_sources_floor_separately_and_observations_reduce_available_budget() {
    let p = policy();
    let (seal, mut close) = pair(&p);
    let mut engine = Review::new(p).unwrap();
    engine.apply(Event::Seal(seal)).unwrap();
    close.fresh = 4_000_000;
    close.recycled = 4_000_000;
    close.contribution_spent = 0;
    for g in &mut close.grades {
        g.decision = Decision::NoAward;
    }
    let out = engine.apply(Event::Close(close)).unwrap();
    assert_eq!(out.contribution_remaining, 0);
    let mut engine = Review::new(p).unwrap();
    let (seal, mut close) = pair(&p);
    engine.apply(Event::Seal(seal)).unwrap();
    let partition = EmissionPartition::from_emission(427_777_777, None);
    close.contribution_spent = partition.slice(EmissionRole::Contribution) - 1_999_999;
    assert_eq!(
        engine
            .apply(Event::Close(close.clone()))
            .unwrap_err()
            .to_string(),
        "forecast envelope exceeded"
    );
    close.contribution_spent -= 1;
    let receipt = engine.apply(Event::Close(close)).unwrap();
    assert_eq!(
        (receipt.forecast_envelope, receipt.contribution_remaining),
        (2_000_000, 0)
    );
}

#[test]
fn journal_rejects_partial_tampered_and_rolled_back_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trial");
    let p = policy();
    let (seal, close) = pair(&p);
    let mut journal = Journal::create(&path, p).unwrap();
    assert!(Journal::create(&path, p).is_err());
    assert_writer_excluded(&path, p, journal.anchor());
    journal.append(Event::Seal(seal)).unwrap();
    let previous = std::fs::read(&path).unwrap();
    journal.append(Event::Close(close)).unwrap();
    let anchor = journal.anchor();
    drop(journal);
    let contents = std::fs::read(&path).unwrap();
    for other in [
        Policy {
            rules: [3; 32],
            ..p
        },
        Policy {
            genesis: [8; 32],
            ..p
        },
        Policy {
            forecast_bps: 6000,
            ..p
        },
    ] {
        assert!(Journal::open(&path, other, anchor).is_err());
    }
    let mut tampered = contents.clone();
    let position = tampered.iter().rposition(|b| *b == b'0').unwrap();
    tampered[position] = b'1';
    for invalid in [
        previous,
        contents[..contents.len() - 1].to_vec(),
        tampered,
        [&contents[..], &[0]].concat(),
    ] {
        std::fs::write(&path, &invalid).unwrap();
        assert!(Journal::open(&path, p, anchor).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), invalid);
    }
}

#[test]
fn invalid_policy_and_oversubscribed_headroom_are_refused() {
    for invalid in [
        Policy {
            heartbeat_seconds: 0,
            ..policy()
        },
        Policy {
            controller_limit_bps: 0,
            ..policy()
        },
        Policy {
            forecast_bps: 499,
            ..policy()
        },
        Policy {
            forecast_bps: 6001,
            ..policy()
        },
        Policy {
            genesis: [0; 32],
            ..policy()
        },
    ] {
        assert!(Review::new(invalid).is_err());
    }
    let p = policy();
    let (seal, mut close) = pair(&p);
    let mut engine = Review::new(p).unwrap();
    engine.apply(Event::Seal(seal)).unwrap();
    close.recycled = 1;
    assert!(engine.apply(Event::Close(close)).is_err());
}

#[test]
fn one_round_has_one_cutoff_and_target_within_a_cohort() {
    let p = policy();
    let (seal, _) = pair(&p);
    for original in &seal.intents {
        for same_owner in [false, true] {
            for change_target in [false, true] {
                let mut review = Review::new(p).unwrap();
                let mut changed = original.clone();
                changed.id = [155; 32];
                if !same_owner {
                    changed.owner = [156; 32];
                }
                if change_target {
                    changed.target += 1;
                } else {
                    changed.cutoff += 1;
                }
                let mut conflict = seal.clone();
                conflict.intents.push(changed);
                let initial = review.anchor();
                assert_eq!(
                    review.apply(Event::Seal(conflict)).unwrap_err().to_string(),
                    "inconsistent round timing"
                );
                assert_eq!(review.anchor(), initial);
                review.apply(Event::Seal(seal.clone())).unwrap();
            }
        }
    }
}

#[test]
fn later_cohort_cannot_shift_a_round_even_for_another_owner() {
    let p = policy();
    let (seal, _) = pair(&p);
    let mut review = Review::new(p).unwrap();
    let first = review.apply(Event::Seal(seal.clone())).unwrap();
    let mut second = seal;
    second.at += 1;
    second.batch = [160; 32];
    for i in &mut second.intents {
        i.id[0] += 1;
        i.owner[0] += 1;
    }
    for index in 0..second.intents.len() {
        for target in [true, false] {
            let mut changed = second.clone();
            if target {
                changed.intents[index].target += 1;
            } else {
                changed.intents[index].cutoff += 1;
            }
            assert_eq!(
                review.apply(Event::Seal(changed)).unwrap_err().to_string(),
                "inconsistent round timing"
            );
            assert_eq!(review.anchor(), first.anchor);
        }
    }
    // Independent owners may enter the same round on the original clock.
    review.apply(Event::Seal(second)).unwrap();
}

#[test]
fn round_clock_is_scoped_to_product() {
    let p = policy();
    let (mut seal, _) = pair(&p);
    seal.intents[1].round = seal.intents[0].round;
    seal.intents[1].owner = seal.intents[0].owner;
    seal.intents[1].payee = seal.intents[0].payee;
    seal.intents[1].controller = seal.intents[0].controller;
    seal.intents[1].cutoff += 1;
    seal.intents[1].target += 1;
    Review::new(p).unwrap().apply(Event::Seal(seal)).unwrap();
}

#[test]
fn uncapped_preview_budgets_match_both_mainnet_sources_at_every_tier() {
    use wrfcoin_shared_protocol::{
        common::constants::BLOCK_TIME_PROGRESSION, consensus::mainnet_supply,
    };
    for &(start, _) in BLOCK_TIME_PROGRESSION {
        for height in [start.saturating_sub(1).max(1), start.max(1), start + 1] {
            let divisor = 378_000_000 / u128::from(compute_target_block_time(height));
            for (fresh, recycled) in [
                (MAX_SUPPLY, 0),
                (0, MAX_SUPPLY),
                (divisor - 1, divisor - 1),
                (divisor, divisor + 1),
                (MAX_SUPPLY / 3, MAX_SUPPLY / 5),
            ] {
                assert_eq!(
                    projected_budgets(height, u64::MAX, fresh, recycled),
                    mainnet_supply::budgets(height, fresh, recycled),
                    "height={height}, fresh={fresh}, recycled={recycled}"
                );
            }
        }
    }
}

mod native_tests;
