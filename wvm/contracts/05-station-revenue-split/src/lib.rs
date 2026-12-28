//! Contract 05: Weather Station / GPU Pool Hosting Revenue Split (40% / 40% / 20%).
//! Exact integer conservation: remainder goes to maintainer so zero dust gets stuck.
#![no_std]
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! { loop {} }

#[link(wasm_import_module = "wrf")]
extern "C" {
    fn storage_get_i64(key: i64) -> i64;
    fn storage_put_i64(key: i64, val: i64) -> i32;
    fn transfer_escrow(to_id: i64, amount: i64) -> i32;
}

const KEY_DISTRIBUTED: i64 = 1;
const BUYER_ID: i64 = 40;
const HOST_ID: i64 = 41;
const MAINTAINER_ID: i64 = 42;
const EPOCH_REVENUE: i64 = 1_003; // odd value tests exact remainder conservation!

/// Returns total distributed (1003), or 0 if already distributed.
#[no_mangle]
pub extern "C" fn distribute() -> i64 {
    unsafe {
        if storage_get_i64(KEY_DISTRIBUTED) == 1 {
            return 0;
        }
        let buyer_share = (EPOCH_REVENUE * 40) / 100;
        let host_share = (EPOCH_REVENUE * 40) / 100;
        let maintainer_share = EPOCH_REVENUE - buyer_share - host_share;
        storage_put_i64(KEY_DISTRIBUTED, 1);
        transfer_escrow(BUYER_ID, buyer_share);
        transfer_escrow(HOST_ID, host_share);
        transfer_escrow(MAINTAINER_ID, maintainer_share);
        buyer_share + host_share + maintainer_share
    }
}
