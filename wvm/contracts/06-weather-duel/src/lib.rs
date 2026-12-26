//! Contract 06: Trustless Head-to-Head Weather Prediction Duel.
//! Settles fairly from consensus-attested temperature using exact integer CRPS.
#![no_std]
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! { loop {} }

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn read_attested_temp_at_height_c_x100(station_id: i64, target_height: i64) -> i64;
    fn score_crps_i128(obs: i64, p10: i64, p50: i64, p90: i64) -> i64;
    fn get_block_height() -> i64;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const KEY_SETTLED: i64 = 1;
const STATION_ID: i64 = 101;
const TARGET_OBS_HEIGHT: i64 = 495;
const SETTLE_HEIGHT: i64 = 500;
const PLAYER_A: i64 = 50;
const PLAYER_B: i64 = 51;
const POT: i64 = 2_000;

/// Player A predicts (1800, 1900, 2000) (19.00 C); Player B predicts (2400, 2500, 2600) (25.00 C).
/// Lower CRPS wins full pot; exact tie splits 50/50.
/// Returns winner id (50/51), 0 on tie, -1 if already settled, or -2 if too early.
#[no_mangle]
pub extern "C" fn settle_duel() -> i64 {
    unsafe {
        if storage_get_i64(KEY_SETTLED) == 1 {
            return -1;
        }
        if get_block_height() < SETTLE_HEIGHT {
            return -2;
        }
        let temp = read_attested_temp_at_height_c_x100(STATION_ID, TARGET_OBS_HEIGHT);
        let err_a = score_crps_i128(temp, 1_800, 1_900, 2_000);
        let err_b = score_crps_i128(temp, 2_400, 2_500, 2_600);
        storage_put_i64(KEY_SETTLED, 1);
        if err_a < err_b {
            transfer_escrow(PLAYER_A, POT);
            PLAYER_A
        } else if err_b < err_a {
            transfer_escrow(PLAYER_B, POT);
            PLAYER_B
        } else {
            let half = POT / 2;
            transfer_escrow(PLAYER_A, half);
            transfer_escrow(PLAYER_B, POT - half);
            0
        }
    }
}
