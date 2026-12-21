use std::io::Write;
use std::process::{Command, Stdio};

fn run_batch(stdin: &str) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_forecast-score-batch"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forecast-score-batch");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code(),
        String::from_utf8(out.stdout).expect("utf8 stdout"),
        String::from_utf8(out.stderr).expect("utf8 stderr"),
    )
}

fn valid_row(commit_id: &str, forecaster: &str, cell: &str, horizon_hours: u32, forecast: f64) -> serde_json::Value {
    serde_json::json!({
        "commit_id": commit_id,
        "forecaster": forecaster,
        "cell": cell,
        "horizon_hours": horizon_hours,
        "valid_at": 1700006400,
        "variables": {
            "temperature_c": {
                "forecast": forecast,
                "truth": 14.0,
                "window": [10.0, 12.0, 14.0, 12.0],
                "reference_forecasts": []
            }
        }
    })
}

fn invalid_row(commit_id: &str, forecaster: &str, cell: &str) -> serde_json::Value {
    serde_json::json!({
        "commit_id": commit_id,
        "forecaster": forecaster,
        "cell": cell,
        "horizon_hours": 6,
        "valid_at": 1700006400,
        "variables": {
            "temperature_c": {
                "forecast": 13.0,
                "truth": 14.0,
                "window": [10.0],
                "reference_forecasts": []
            }
        }
    })
}

#[test]
fn errored_row_does_not_inherit_valid_decision_on_shared_commit_id() {
    for valid_first in [true, false] {
        let forecasts = if valid_first {
            vec![
                valid_row("shared", "0x1", "s1", 6, 13.5),
                invalid_row("shared", "0x2", "s1"),
            ]
        } else {
            vec![
                invalid_row("shared", "0x2", "s1"),
                valid_row("shared", "0x1", "s1", 6, 13.5),
            ]
        };
        let req = serde_json::json!({
            "skill_definition": "mae_clim",
            "anti_gaming": {"enabled": false},
            "cap_per_cell_lead": 2,
            "baseline": 0.1,
            "forecasts": forecasts,
        });
        let (code, stdout, stderr) = run_batch(&req.to_string());
        assert_eq!(code, Some(0), "stderr: {stderr}");
        let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
        let rows = v["forecasts"].as_array().expect("forecasts array");
        assert_eq!(rows.len(), 2);
        let (ok_row, err_row) = if valid_first { (&rows[0], &rows[1]) } else { (&rows[1], &rows[0]) };
        assert!(ok_row["score"].is_object());
        assert!(ok_row.get("error").is_none());
        assert_eq!(ok_row["decision"]["selected"], true);
        assert!(err_row.get("score").is_none());
        assert!(err_row["error"].is_string());
        assert!(err_row.get("decision").is_none(), "errored row must not inherit decision: {err_row}");
    }
}

#[test]
fn duplicate_valid_commit_ids_across_cap_groups_exit_nonzero_with_clean_stdout() {
    let req = serde_json::json!({
        "skill_definition": "mae_clim",
        "anti_gaming": {"enabled": false},
        "cap_per_cell_lead": 1,
        "baseline": 0.1,
        "forecasts": [
            valid_row("dup", "0x1", "s1", 6, 13.5),
            valid_row("dup", "0x2", "s2", 6, 13.5),
        ],
    });
    let (code, stdout, stderr) = run_batch(&req.to_string());
    assert_eq!(code, Some(2));
    assert!(stdout.is_empty(), "expected clean stdout on refusal, got: {stdout}");
    assert!(stderr.contains("duplicate valid commit_id"), "unexpected stderr: {stderr}");
}

#[test]
fn zero_hour_forecast_matches_one_hour_lag_clamp_at_cli_boundary() {
    let req = serde_json::json!({
        "skill_definition": "rmse_sigma",
        "anti_gaming": {"enabled": true},
        "cap_per_cell_lead": 5,
        "baseline": 0.1,
        "forecasts": [
            valid_row("h0", "0x1", "s1", 0, 13.5),
            valid_row("h1", "0x2", "s1", 1, 13.5),
        ],
    });
    let (code, stdout, stderr) = run_batch(&req.to_string());
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
    let rows = v["forecasts"].as_array().unwrap();
    assert_eq!(rows[0]["score"]["metrics"]["skill_score"], rows[1]["score"]["metrics"]["skill_score"]);
    assert_eq!(rows[0]["score"]["per_variable"][0]["reference"], rows[1]["score"]["per_variable"][0]["reference"]);
}

#[test]
fn mixed_successes_and_errors_preserve_input_order_and_schema() {
    let req = serde_json::json!({
        "skill_definition": "mae_clim",
        "anti_gaming": {"enabled": false},
        "cap_per_cell_lead": 2,
        "baseline": 0.1,
        "forecasts": [
            invalid_row("id-0", "0x0", "s1"),
            valid_row("id-1", "0x1", "s1", 6, 13.5),
            invalid_row("id-2", "0x2", "s1"),
            valid_row("id-3", "0x3", "s1", 6, 13.9),
        ],
    });
    let (code, stdout, stderr) = run_batch(&req.to_string());
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
    assert_eq!(v["skill_definition"], "mae_clim");
    assert_eq!(v["anti_gaming"], false);
    let rows = v["forecasts"].as_array().unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r["commit_id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["id-0", "id-1", "id-2", "id-3"]);
    assert!(rows[0].get("decision").is_none() && rows[0]["error"].is_string());
    assert!(rows[1]["decision"]["selected"].is_boolean() && rows[1]["score"].is_object());
    assert!(rows[2].get("decision").is_none() && rows[2]["error"].is_string());
    assert!(rows[3]["decision"]["selected"].is_boolean() && rows[3]["score"].is_object());
}

#[test]
fn invalid_top_level_inputs_exit_two_with_clean_stdout() {
    for bad in ["", "{not-json", r#"{"cap_per_cell_lead":1,"baseline":0.1,"forecasts":[]}"#, r#"{"skill_definition":"mae_clim","cap_per_cell_lead":1,"baseline":0.1,"forecasts":[],"extra":true}"#] {
        let (code, stdout, stderr) = run_batch(bad);
        assert_eq!(code, Some(2), "input: {bad}");
        assert!(stdout.is_empty(), "expected clean stdout for {bad}, got: {stdout}");
        assert!(stderr.contains("invalid request"), "input: {bad}, stderr: {stderr}");
    }
}
