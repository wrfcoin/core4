//! Contract 03: Energy / Grid Cooling Degree-Day (CDD) Hedge.
//! Pays proportional rebate per 0.01 C above 18.00 C, capped at escrowed collateral.
#![no_std]
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! { loop {} }

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn read_attested_temp_c_x100(station_id: i64, max_age_blocks: i64) -> i64;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const KEY_SETTLED: i64 = 1;
const KEY_CDD_X100: i64 = 2;
const STATION_ID: i64 = 101;
const BASE_TEMP_C_X100: i64 = 1_800; // 18.00 C
const RATE_PER_UNIT: i64 = 2;        // 2 units per 0.01 C above base
const MAX_PAYOUT: i64 = 4_000;
const UTILITY_BUYER_ID: i64 = 20;

/// Returns exact payout transferred (0 if temp <= 18.00 C, -1 if already settled).
#[no_mangle]
pub extern "C" fn settle_cdd() -> i64 {
    unsafe {
        if storage_get_i64(KEY_SETTLED) == 1 {
            return -1;
        }
        let temp = read_attested_temp_c_x100(STATION_ID, 15);
        let cdd_x100 = if temp > BASE_TEMP_C_X100 {
            temp - BASE_TEMP_C_X100
        } else {
            0
        };
        storage_put_i64(KEY_CDD_X100, cdd_x100);
        storage_put_i64(KEY_SETTLED, 1);
        if cdd_x100 == 0 {
            return 0;
        }
        let mut payout = cdd_x100.saturating_mul(RATE_PER_UNIT);
        if payout > MAX_PAYOUT {
            payout = MAX_PAYOUT;
        }
        transfer_escrow(UTILITY_BUYER_ID, payout);
        payout
    }
}
