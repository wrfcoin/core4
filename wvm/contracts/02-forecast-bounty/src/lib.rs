//! Contract 02: Severe-Event Forecast Tournament Bounty (integer CRPS winner-take-all).
#![no_std]
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! { loop {} }

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn read_attested_wind_at_height_cm_s(station_id: i64, target_height: i64) -> i64;
    fn score_crps_i128(obs: i64, p10: i64, p50: i64, p90: i64) -> i64;
    fn get_block_height() -> i64;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const KEY_SETTLED: i64 = 1;
const KEY_WINNER: i64 = 2;
const KEY_WIN_CRPS: i64 = 3;
const STATION_ID: i64 = 101;
const TARGET_OBS_HEIGHT: i64 = 495;
const SETTLE_HEIGHT: i64 = 500;
const BOUNTY_POOL: i64 = 10_000;

/// Compares Forecaster A (id=10, p10=2300,p50=2600,p90=2900) vs Forecaster B (id=11, p10=1800,p50=2000,p90=2200).
/// Strictly lower CRPS wins (exact tie splits 50/50).
/// Returns winner account id (or 0 on tie, -1 if already settled, -2 if too early).
#[no_mangle]
pub extern "C" fn settle_tournament() -> i64 {
    unsafe {
        if storage_get_i64(KEY_SETTLED) == 1 {
            return -1;
        }
        if get_block_height() < SETTLE_HEIGHT {
            return -2;
        }
        let obs = read_attested_wind_at_height_cm_s(STATION_ID, TARGET_OBS_HEIGHT);
        let crps_a = score_crps_i128(obs, 2_300, 2_600, 2_900);
        let crps_b = score_crps_i128(obs, 1_800, 2_000, 2_200);
        storage_put_i64(KEY_SETTLED, 1);
        if crps_a < crps_b {
            storage_put_i64(KEY_WINNER, 10);
            storage_put_i64(KEY_WIN_CRPS, crps_a);
            transfer_escrow(10, BOUNTY_POOL);
            10
        } else if crps_b < crps_a {
            storage_put_i64(KEY_WINNER, 11);
            storage_put_i64(KEY_WIN_CRPS, crps_b);
            transfer_escrow(11, BOUNTY_POOL);
            11
        } else {
            let half = BOUNTY_POOL / 2;
            transfer_escrow(10, half);
            transfer_escrow(11, BOUNTY_POOL - half);
            0
        }
    }
}
