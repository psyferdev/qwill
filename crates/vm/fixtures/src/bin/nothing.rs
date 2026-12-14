//! Does nothing, successfully.
#![no_std]
#![no_main]
use qwill_vm_fixtures as _;

#[no_mangle]
pub extern "C" fn call() -> i32 {
    0
}
