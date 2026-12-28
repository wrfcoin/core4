//! Contract 04: Carbon / Watershed MRV Milestone Escrow.
//! Releases a tranche only after milestone height AND attested habitable conditions [0C, 40C].
#![no_std]
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! { loop {} }

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn read_attested_temp_c_x100(station_id: i64, max_age_blocks: i64) -> i64;
    fn get_block_height() -> i64;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const KEY_RELEASED: i64 = 1;
const STATION_ID: i64 = 101;
const MILESTONE_HEIGHT: i64 = 500;
const MIN_TEMP_X100: i64 = 0;      // 0.00 C
const MAX_TEMP_X100: i64 = 4_000;  // 40.00 C
const PROJECT_ID: i64 = 30;
const TRANCHE_AMOUNT: i64 = 3_000;

/// Returns: 1=RELEASED, 0=CONDITIONS_NOT_MET, 2=ALREADY_RELEASED, 3=MILESTONE_NOT_REACHED.
#[no_mangle]
pub extern "C" fn release_tranche() -> i64 {
    unsafe {
        if storage_get_i64(KEY_RELEASED) == 1 {
            return 2;
        }
        if get_block_height() < MILESTONE_HEIGHT {
            return 3;
        }
        let temp = read_attested_temp_c_x100(STATION_ID, 20);
        if temp < MIN_TEMP_X100 || temp > MAX_TEMP_X100 {
            return 0;
        }
        storage_put_i64(KEY_RELEASED, 1);
        transfer_escrow(PROJECT_ID, TRANCHE_AMOUNT);
        1
    }
}
