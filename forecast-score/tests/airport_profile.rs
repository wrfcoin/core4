//! Offline interoperability tests. No payment, node, or scheduling path.
use sha2::{Digest, Sha256};
use wrfcoin_forecast_score::airport_pilot::{
    Grid, MISSING, PilotError, Qualification, evaluate, forecast_from_desktop, qualify,
    validate_grid,
};

fn wire(rows: &Grid) -> Vec<u8> {
    rows.iter()
        .flatten()
        .flat_map(|q| q.to_le_bytes())
        .collect()
}

fn synthetic(day: i32) -> (Vec<u8>, Grid, Grid) {
    let mut points = Vec::new();
    let mut reference = [[0i16; 5]; 500];
    let mut truth = [[0i16; 5]; 500];
    for i in 0i32..500 {
        let t = -160 + (i * 7 + day) % 500;
        let raw = [
            t,
            t - 75,
            9800 + (day + i) % 500,
            -135 + (i * 5 + day) % 240,
            78 - (day * 3 + i) % 205,
        ];
        let n = i as usize;
        truth[n] = raw.map(|v| v as i16);
        for (j, v) in raw.iter().enumerate() {
            reference[n][j] = (*v + 5 + (i + j as i32 + day) % 9) as i16;
        }
        let proposed: [i16; 5] =
            std::array::from_fn(|j| (raw[j] + 2 + (2 * i + 3 * j as i32 + day) % 8) as i16);
        for method in [truth[n], reference[n], proposed] {
            for value in method {
                points.extend_from_slice(&value.to_le_bytes());
            }
        }
        if i % 19 == 0 {
            truth[n][2] = MISSING;
        }
        if (i + day) % 21 == 0 {
            truth[n][4] = MISSING;
        }
        if (i + 2 * day) % 23 == 0 {
            truth[n][1] = (t + 5) as i16;
        }
    }
    (points, reference, truth)
}

#[test]
fn independent_sixty_round_control_uses_the_preselected_method_only() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("airport-vectors.json")).unwrap();
    let (mut packed, mut selected) = (Sha256::new(), Sha256::new());
    let mut history = Vec::new();
    let mut least = 500;
    for day in 0..60 {
        let (bytes, benchmark, truth) = synthetic(day);
        assert_eq!(forecast_from_desktop(&bytes, 1).unwrap(), benchmark);
        let pick = forecast_from_desktop(&bytes, 2).unwrap();
        packed.update(&bytes);
        selected.update(wire(&pick));
        let losses = evaluate(&pick, &benchmark, &truth).unwrap();
        for field in losses.cells() {
            least = least.min(field[0]);
        }
        history.push(Some(losses));
    }
    assert_eq!(
        hex::encode(packed.finalize()),
        expected["all_methods_sha256"].as_str().unwrap()
    );
    assert_eq!(
        hex::encode(selected.finalize()),
        expected["selected_sha256"].as_str().unwrap()
    );
    assert_eq!(expected["least_matched"], least);
    for (i, which) in [(0, "first"), (59, "last")] {
        assert_eq!(
            serde_json::to_value(history[i].as_ref().unwrap().cells()).unwrap(),
            expected[which]
        );
    }
    for window in [30, 60] {
        let rules = Qualification {
            window,
            minimum_millionths: 20000,
        };
        assert_eq!(qualify(&history[..window - 1], rules).unwrap(), None);
        let actual = qualify(&history, rules).unwrap().unwrap();
        let row = &expected["windows"][window.to_string()];
        assert!(row["qualified"].as_bool().unwrap());
        assert_eq!(serde_json::to_value(actual).unwrap(), row["millionths"]);
        let skipped = history[59].take();
        assert_eq!(qualify(&history, rules).unwrap(), None);
        history[59] = skipped;
    }
}

#[test]
fn withheld_truth_differs_from_invalid_forecast() {
    let (bytes, benchmark, mut truth) = synthetic(3);
    let pick = forecast_from_desktop(&bytes, 2).unwrap();
    for bad in [&bytes[..14999], &bytes[..5000], &[0u8; 15001][..]] {
        assert_eq!(
            forecast_from_desktop(bad, 1).err(),
            Some(PilotError::Layout)
        );
    }
    assert_eq!(
        forecast_from_desktop(&bytes, 3).err(),
        Some(PilotError::Layout)
    );
    for row in [
        [10, 15, 10000, 0, 0],
        [10, 5, 10000, 900, 1],
        [10, 5, MISSING, 0, 0],
        [10, 5, 11000, 0, 0],
        [10, 5, 10000, 0, MISSING],
    ] {
        let mut invalid = pick;
        invalid[499] = row;
        assert!(validate_grid(&invalid).is_err());
        assert!(evaluate(&invalid, &benchmark, &truth).is_err());
        assert!(evaluate(&pick, &invalid, &truth).is_err());
    }
    assert_eq!(
        evaluate(&pick, &benchmark, &benchmark),
        Err(PilotError::ZeroReference)
    );
    // One zero reference denominator voids the common round. The book
    // retains it separately and must not append a missed personal reveal.
    let mut partial = truth;
    for (actual, reference) in partial.iter_mut().zip(&benchmark) {
        actual[2] = reference[2];
    }
    assert_eq!(evaluate(&pick, &benchmark, &partial), Err(PilotError::ZeroReference));
    let skill = evaluate(&pick, &benchmark, &truth).unwrap();
    for window in [30, 60] {
        let terms = Qualification { window, minimum_millionths: 20_000 };
        let history = vec![Some(skill); window];
        assert!(qualify(&history, terms).unwrap().is_some());
    }
    for row in truth.iter_mut().take(51) {
        row[1] = MISSING;
    }
    assert_eq!(
        evaluate(&pick, &benchmark, &truth),
        Err(PilotError::Coverage)
    );
}

#[test]
fn missing_reveal_is_a_penalty_and_bad_current_result_is_ineligible() {
    let (bytes, baseline, truth) = synthetic(1);
    let proposed = forecast_from_desktop(&bytes, 2).unwrap();
    let score = evaluate(&proposed, &baseline, &truth).unwrap();
    let rules = Qualification {
        window: 30,
        minimum_millionths: 20000,
    };
    let mut history = vec![Some(score); 30];
    assert!(qualify(&history, rules).unwrap().is_some());
    history[12] = None;
    assert!(qualify(&history, rules).unwrap().is_none());
    history[12] = Some(score);
    history[29] = Some(evaluate(&baseline, &baseline, &truth).unwrap());
    assert!(qualify(&history, rules).unwrap().is_none());
    assert!(qualify(&history, Qualification { window: 0, ..rules }).is_err());
}
