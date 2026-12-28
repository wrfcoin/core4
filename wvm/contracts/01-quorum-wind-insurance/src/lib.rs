//! Contract 01: Parametric Wind Insurance with 3-Station Median Quorum.
//! One glitchy or spoofed sensor cannot trigger a payout.
#![no_std]
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! { loop {} }

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn read_attested_median_wind_cm_s(ids_ptr: i32, count: i32, max_age_blocks: i64) -> i64;
    fn get_block_height() -> i64;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const STATION_IDS: [i64; 3] = [101, 102, 103];
const KEY_PAID: i64 = 1;
const KEY_MEDIAN_WIND: i64 = 2;
const THRESHOLD_CM_S: i64 = 2_500;
const DISPUTE_UNLOCK_HEIGHT: i64 = 500;
const MAX_AGE_BLOCKS: i64 = 15;
const BENEFICIARY_ID: i64 = 2;
const PAYOUT: i64 = 5_000;

/// Returns: 1=PAID, 0=BELOW_THRESHOLD, 2=ALREADY_PAID, 3=DISPUTE_WINDOW_OPEN.
#[no_mangle]
pub extern "C" fn settle() -> i64 {
    unsafe {
        if storage_get_i64(KEY_PAID) == 1 {
            return 2;
        }
        if get_block_height() < DISPUTE_UNLOCK_HEIGHT {
            return 3;
        }
        let median_wind = read_attested_median_wind_cm_s(
            STATION_IDS.as_ptr() as i32,
            STATION_IDS.len() as i32,
            MAX_AGE_BLOCKS,
        );
        storage_put_i64(KEY_MEDIAN_WIND, median_wind);
        if median_wind < THRESHOLD_CM_S {
            return 0;
        }
        storage_put_i64(KEY_PAID, 1);
        transfer_escrow(BENEFICIARY_ID, PAYOUT);
        1
    }
}
