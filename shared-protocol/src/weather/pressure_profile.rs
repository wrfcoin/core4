//! Signed pressure-profile result for native Mainnet station observations.
//! See docs/PRESSURE_PROFILE.md for units, rounding and the independent algorithm.
//! Signatures attest to a result. They do not prove sensor accuracy or CPU time.
use crate::blockchain::transaction::{RevealPayload, Transaction};
use crate::common::constants::{BLOCK_TIME_PROGRESSION, MIN_COMPUTE_WORK_FACTOR};
use crate::consensus::proof_of_publishing::{commit_window_blocks, compute_target_block_time, GENESIS_BLOCK_TIME};
use crate::crypto::{hash::hash_bytes, mainnet};
use std::sync::OnceLock;

pub const TASK: &str = "pressure-profile-v1";
const LEVELS: usize = 1000;
const ONE: u128 = 1_000_000_000_000_000;
const G: u128 = 980_665; // 9.80665 m/s², scaled by 10^5
const TWO_RT: u128 = 2 * 28_705 * 28_815 * 10; // 2 * 287.05 * 288.15, scaled by 10^5

/// This rule is independent of operator environment and wall clock.
pub fn required_factor(height: u64) -> u64 {
    MIN_COMPUTE_WORK_FACTOR * GENESIS_BLOCK_TIME / compute_target_block_time(height)
}

/// At earliest inclusion h, cover one commit window in the pool and the
/// entire legal commit-to-reveal window. The tier can only rise. This never
/// extends a deadline or allows an old, lower resolution after a transition.
pub fn prepared_factor(h: u64) -> u64 {
    required_factor(h.saturating_add(commit_window_blocks(h).saturating_mul(2)))
}

/// Parse the submitted JSON decimal without a second floating point conversion.
/// Centi-hectopascals are whole pascals. Round additional digits half up.
pub fn pressure_pa(data: &serde_json::Value) -> Option<u32> {
    let serde_json::Value::Number(n) = data.get("pressure_hpa")? else { return None };
    let text = n.to_string();
    let (whole, fractional) = text.split_once('.').unwrap_or((&text, ""));
    if !fractional.bytes().all(|d| d.is_ascii_digit()) { return None; }
    let digit = |i: usize| u32::from(fractional.as_bytes().get(i).copied().unwrap_or(b'0') - b'0');
    whole.parse::<u32>().ok()?.checked_mul(100)?
        .checked_add(digit(0) * 10 + digit(1) + u32::from(digit(2) >= 5))
        .filter(|&p| (30_000..=120_000).contains(&p))
}

// Only the nine protocol resolutions can allocate a cache entry. The
// dimensionless ratios are independent of the observation. A cold validator
// computes them once per tier. No untrusted iteration count or float math.
fn ratios(factor: u64) -> Option<&'static [u64; LEVELS]> {
    static TABLES: [OnceLock<[u64; LEVELS]>; BLOCK_TIME_PROGRESSION.len()] =
        [const { OnceLock::new() }; BLOCK_TIME_PROGRESSION.len()];
    let tier = BLOCK_TIME_PROGRESSION.iter().position(|&(h, _)| required_factor(h) == factor)?;
    Some(TABLES[tier].get_or_init(|| {
        let substeps = factor / LEVELS as u64;
        let k = TWO_RT * u128::from(substeps);
        let mut ratio = ONE;
        std::array::from_fn(|_| {
            for _ in 0..substeps {
                ratio = (ratio * (k - G) + (k + G) / 2) / (k + G);
            }
            ratio as u64
        })
    }))
}

/// Recompute the observation-specific result. Each reported pressure is in
/// micro-Pa at an integer metre above the input pressure's reference level.
pub fn profile_hash(commit: &str, pa: u32, factor: u64) -> Option<String> {
    if !(30_000..=120_000).contains(&pa) || commit.len() != 64 || commit.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let mut bytes = Vec::with_capacity(LEVELS * 8 + 80);
    bytes.extend_from_slice(TASK.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&hex::decode(commit).ok()?);
    bytes.extend_from_slice(&factor.to_be_bytes());
    bytes.extend_from_slice(&u64::from(pa).to_be_bytes());
    for &ratio in ratios(factor)? {
        let p = (u128::from(pa) * u128::from(ratio) + 500_000_000) / 1_000_000_000;
        bytes.extend_from_slice(&(p as u64).to_be_bytes());
    }
    Some(hash_bytes(&bytes).to_hex())
}

pub fn valid(payload: &RevealPayload, height: u64) -> bool {
    let Some(r) = payload.compute_receipt.as_ref() else { return false };
    if payload.contribution_type != "contribution" || r.task_id != TASK
        || r.nonce != payload.commit_id || r.completed_at <= 0
        || !mainnet::valid_key(&r.worker_id)
        || (r.work_factor != required_factor(height)
            && r.work_factor != prepared_factor(height))
        || !r.has_valid_signature_for(mainnet::CHAIN_ID, "mainnet")
    {
        return false;
    }
    let Some(pa) = pressure_pa(&payload.data) else { return false };
    Transaction::compute_commit_id(
        &payload.data, &payload.nonce, &payload.station_id, payload.timestamp, "contribution",
    ) == payload.commit_id
        && profile_hash(&payload.commit_id, pa, r.work_factor).as_deref() == Some(r.work_hash.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_receipt_is_bound_to_the_exact_reading_and_network() {
        let v: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/common/pressure-profile.json"
        )).unwrap();
        let mut p: RevealPayload = serde_json::from_value(v["reveal"].clone()).unwrap();
        assert!(valid(&p, 101));
        assert!(!valid(&p, 1000), "old work tier");
        let receipt = p.compute_receipt.clone().unwrap();
        assert!(!receipt.has_valid_signature_for("888", "testnet"));
        p.compute_receipt = None;
        assert!(!valid(&p, 101));
        p.compute_receipt = Some(receipt.clone());
        p.data["pressure_hpa"] = json!(999);
        assert!(!valid(&p, 101));
        p.data["pressure_hpa"] = json!(1013.25);
        p.timestamp += 1;
        assert!(!valid(&p, 101));
        p.timestamp -= 1;
        p.compute_receipt.as_mut().unwrap().work_hash = "0".repeat(64);
        assert!(!valid(&p, 101));
        p.compute_receipt = Some(receipt);
        p.compute_receipt.as_mut().unwrap().signature = None;
        assert!(!valid(&p, 101));
    }

    #[test]
    fn signed_profile_vectors_cover_every_tier() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/common/pressure-vectors.json"
        )).unwrap();
        let rows = vectors["vectors"].as_array().unwrap();
        assert_eq!(rows.len(), BLOCK_TIME_PROGRESSION.len());
        for (row, &(start,_)) in rows.iter().zip(BLOCK_TIME_PROGRESSION) {
            let p: RevealPayload = serde_json::from_value(row["reveal"].clone()).unwrap();
            let h = start.max(1);
            assert_eq!(row["job"]["height"], h);
            assert_eq!(row["job"]["factor"], required_factor(h));
            assert_eq!(row["job"]["pa"], pressure_pa(&p.data).unwrap());
            assert!(valid(&p,h));
            if start >= 1000 {
                // Allow one commit window in the pool and the entire legal
                // reveal interval. Never accept a lower tier after the step.
                let window = crate::consensus::proof_of_publishing::commit_window_blocks(h-1);
                assert!(valid(&p,h-2*window), "prepared job cannot survive a legal delay before {h}");
                assert!(valid(&p,h+1), "delayed reveal after {h}");
                assert!(!valid(&p,h-2*window-1), "premature tier at {h}");
            }
        }
        for pair in vectors["rounding"].as_array().unwrap() {
            assert_eq!(pressure_pa(&json!({"pressure_hpa":pair[0]})).unwrap(), pair[1].as_u64().unwrap() as u32);
        }
    }

    #[test]
    fn profiles_match_independent_integer_model() {
        assert_eq!(pressure_pa(&json!({"pressure_hpa":1013.25})), Some(101325));
        assert_eq!(pressure_pa(&json!({"pressure_hpa":1013.255})), Some(101326));
        for data in [json!({}), json!({"pressure_hpa":"10"}), json!({"pressure_hpa":0}),
                     json!({"pressure_hpa":-1}), json!({"pressure_hpa":999999999}), json!({"pressure_hpa":299.99}), json!({"pressure_hpa":1200.01})] {
            assert_eq!(pressure_pa(&data), None);
        }
        assert_eq!(profile_hash(&"0".repeat(64), 101325, 1000).unwrap(),
            "fa8f134740d217983d5bc745073b1be9d45098ab7570449d0e3dd8a38128c265");
        assert_eq!(profile_hash(&format!("{:064}",1), 99981, 2000).unwrap(),
            "73b22602ba1ce172e6c5999381b1235a26cd9065c438dd7476a7fd80ffdb9af9");
        assert!(profile_hash(&"a".repeat(64), 101325, u64::MAX).is_none());
        assert!(profile_hash(&"a".repeat(64), 101325, 0).is_none());
        assert_eq!(required_factor(999), 1000);
        assert_eq!(required_factor(1000), 2000);
        assert_eq!(required_factor(10_000_000), 14_400_000);
    }
}
