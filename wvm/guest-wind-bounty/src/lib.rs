//! Zero-Solidity `#![no_std]` Rust smart contract compiled to `wasm32-unknown-unknown`.
//!
//! Demonstrates reusing Rust business logic (modeled after `defi-protocols`
//! parametric/bounty contracts) directly inside WRFCoin's `wasmi` WVM.

#![no_std]

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {}
}

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn read_attested_wind_cm_s(station_id: i64, max_age_blocks: i64) -> i64;
    fn score_crps_i128(obs: i64, p10: i64, p50: i64, p90: i64) -> i64;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const KEY_PAID: i64 = 1;
const KEY_LAST_CRPS: i64 = 2;
const STATION_ID: i64 = 101;
const MAX_AGE_BLOCKS: i64 = 10;
const WIND_THRESHOLD_CM_S: i64 = 2_500;
const BENEFICIARY_ID: i64 = 2;
const PAYOUT_AMOUNT: i64 = 5_000;

/// Settle a parametric wind-speed bounty using consensus-attested data and
/// integer CRPS scoring — 100% pure Rust, zero Solidity, zero floats.
/// Returns: 1 = PAID, 0 = BELOW_THRESHOLD, 2 = ALREADY_PAID.
#[no_mangle]
pub extern "C" fn settle_bounty() -> i64 {
    unsafe {
        if storage_get_i64(KEY_PAID) == 1 {
            return 2;
        }
        let wind = read_attested_wind_cm_s(STATION_ID, MAX_AGE_BLOCKS);
        let crps = score_crps_i128(wind, 2_200, 2_500, 2_800);
        storage_put_i64(KEY_LAST_CRPS, crps);
        if wind < WIND_THRESHOLD_CM_S {
            return 0;
        }
        storage_put_i64(KEY_PAID, 1);
        transfer_escrow(BENEFICIARY_ID, PAYOUT_AMOUNT);
        1
    }
}
